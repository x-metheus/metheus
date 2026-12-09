import { useEffect, useState } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import type { DaemonUpdate } from "../hooks/use-daemon-update.ts";
import {
  dismissAppUpdate, dismissCombinedUpdate, dismissDaemonUpdate, useAppUi, useDismissedCombinedUpdate, useDismissedDaemonUpdateVersion,
} from "../lib/appUiStore.ts";
import { installAppUpdate, watchAppUpdates } from "../lib/appUpdates.ts";
import { connectionChanged, resultOf } from "../lib/daemonIpc.ts";
import { daemonHealthProtocol } from "../lib/daemonProtocol.ts";
import { commands, type ConnectionScope, type ReadyUpdate, type UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { isCurrentConnection } from "../lib/pairing.ts";
import { problemFromError } from "../lib/problems.ts";
import { DaemonUpdateConfirmation, DaemonUpdateInstallButton } from "./DaemonUpdateConfirmation.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { RemoteInstallConfirmation, remoteUpdateWarning, UpdateInstallActions, useRemoteUpdateWarning } from "./UpdateInstallActions.tsx";

export function AppUpdateBanner({ daemonUpdate, remoteScope, protocolBlocked, onDaemonStarted }: {
  daemonUpdate?: DaemonUpdate | undefined;
  remoteScope?: ConnectionScope | undefined;
  protocolBlocked?: boolean;
  onDaemonStarted?: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<UpdateState>();
  const [pending, setPending] = useState<"install" | "releaseNotes" | "retry" | "start" | "dismiss">();
  const [problem, setProblem] = useState<DisplayProblem>();
  const [combinedConfirmation, setCombinedConfirmation] = useState<string>();
  const dismissed = useAppUi(state => state.dismissedUpdateVersion);
  const dismissedDaemon = useDismissedDaemonUpdateVersion(daemonUpdate?.scope.expectedOrigin);
  useEffect(() => watchAppUpdates(setState, () => {}), []);

  async function runAction(action: NonNullable<typeof pending>, request: () => Promise<unknown>) {
    setProblem(undefined);
    setPending(action);
    try { await request(); }
    catch (error) { setProblem(problemFromError(error)); }
    finally { setPending(undefined); }
  }

  const recovery = state?.recovery;
  const notice = recovery?.notice;
  const failedVersion = notice && "version" in notice ? notice.version : undefined;
  const daemonStopped = notice?.kind === "manual_daemon_stopped" || notice?.kind === "update_failed_and_daemon_stopped";
  const recoveryTitle = failedVersion ? translate(locale, "update.didNotApply", { version: failedVersion })
    : daemonStopped ? translate(locale, "update.daemonStopped") : undefined;
  const ready = state?.ready;
  const retryUpdate = ready && ready.version === failedVersion ? ready : undefined;
  const daemonState = daemonUpdate?.status?.state;
  const daemonVersion = daemonState?.kind === "ready" ? daemonState.version : undefined;
  const combinedAppVersion = !recovery && daemonVersion ? ready?.version : undefined;
  const combinedDismissed = useDismissedCombinedUpdate(daemonUpdate?.scope.expectedOrigin, combinedAppVersion, daemonVersion);
  const showDaemonReady = combinedAppVersion ? !combinedDismissed : daemonVersion !== dismissedDaemon;
  const showReady = !protocolBlocked && ready && ready.version !== dismissed && !retryUpdate && !combinedAppVersion;
  const busy = pending !== undefined;
  const warning = useRemoteUpdateWarning(remoteScope, ready);
  const warningKey = warning?.confirmationKey;
  useEffect(() => {
    setCombinedConfirmation(current => current === warningKey ? current : undefined);
  }, [warningKey]);
  const installLabel = translate(locale, "update.install");

  async function installBoth(update: DaemonUpdate, daemonVersion: string, app: ReadyUpdate) {
    const confirmed = await update.install(daemonVersion);
    if (!isCurrentConnection(update.scope)) throw connectionChanged();
    if (!confirmed) return;
    const restartedWarning = remoteUpdateWarning(remoteScope, app, daemonHealthProtocol(update.scope), locale);
    if (restartedWarning) {
      setCombinedConfirmation(restartedWarning.confirmationKey);
      return;
    }
    await installAppUpdate(app.version, locale);
  }

  function releaseActions(update: ReadyUpdate, action: "install" | "retry") {
    return <UpdateInstallActions version={update.version} warning={warning} size="sm" showReleaseNotes={action === "install"}
      label={translate(locale, action === "retry" ? "conversation.retry" : "update.installAndRestart")}
      disabled={busy} installing={pending === action}
      onInstall={confirmedWarning => void runAction(action, () => installAppUpdate(update.version, locale, confirmedWarning))}
      onOpenRelease={url => void runAction("releaseNotes", () => resultOf(commands.openBrowser(url)))} />;
  }

  return <>
    {remoteScope && ready && warning && combinedConfirmation === warning.confirmationKey &&
      <RemoteInstallConfirmation key={combinedConfirmation} label={translate(locale, "update.installAndRestart")}
        warning={warning.text} onDismiss={() => setCombinedConfirmation(undefined)}
        install={() => {
          setCombinedConfirmation(undefined);
          void runAction("install", () => {
            if (!isCurrentConnection(remoteScope)) throw connectionChanged();
            return installAppUpdate(ready.version, locale, warning.text);
          });
        }} />}
    {recovery && <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="grid gap-1" role="status">
          {recoveryTitle && <AlertTitle>{recoveryTitle}</AlertTitle>}
          {retryUpdate && warning && <AlertDescription>{warning.text}</AlertDescription>}
          {failedVersion && daemonStopped && <AlertDescription>{translate(locale, "update.daemonStopped")}</AlertDescription>}
          {recovery.error && <ProblemDisplay variant="inline" problem={problemFromError(recovery.error)} />}
        </div>
        <div className="flex flex-wrap gap-2">
          {failedVersion && (retryUpdate ? releaseActions(retryUpdate, "retry") :
            <Button type="button" size="sm" disabled={busy} onClick={() => setProblem({ code: "shell_update_unavailable" })}>
              {translate(locale, "conversation.retry")}
            </Button>)}
          {daemonStopped && <Button type="button" size="sm" disabled={busy}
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
          {warning && <AlertDescription>{warning.text}</AlertDescription>}
        </div>
        <div className="flex flex-wrap gap-2">
          {releaseActions(ready, "install")}
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => {
            setProblem(undefined);
            dismissAppUpdate(ready.version);
          }}>
            {translate(locale, "update.later")}
          </Button>
        </div>
      </div>
    </Alert>}
    {!protocolBlocked && daemonUpdate && daemonVersion && showDaemonReady &&
      <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
        <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
          <div role="status">
            <AlertTitle>{combinedAppVersion
              ? translate(locale, "update.combinedReady", { daemonVersion, appVersion: combinedAppVersion })
              : translate(locale, "daemonUpdate.bannerReady", { version: daemonVersion })}</AlertTitle>
            {daemonUpdate.installing && <AlertDescription>{translate(locale, "daemonUpdate.installing")}</AlertDescription>}
          </div>
          <div className="flex flex-wrap gap-2">
            {combinedAppVersion && ready ? <DaemonUpdateConfirmation
              key={JSON.stringify([daemonUpdate.scope, daemonVersion, combinedAppVersion])}
              version={daemonVersion} appVersion={combinedAppVersion} label={installLabel}
              onConfirm={() => void runAction("install", () => installBoth(daemonUpdate, daemonVersion, ready))}
              trigger={<Button type="button" size="sm" disabled={busy || daemonUpdate.installing}>
                {daemonUpdate.installing && <Spinner data-icon="inline-start" />}{installLabel}
              </Button>} /> : <DaemonUpdateInstallButton update={daemonUpdate} version={daemonVersion} />}
            <Button type="button" size="sm" variant="ghost" disabled={daemonUpdate.installing || (combinedAppVersion !== undefined && busy)}
              onClick={() => {
                const { expectedOrigin } = daemonUpdate.scope;
                if (combinedAppVersion) {
                  setProblem(undefined);
                  dismissCombinedUpdate(expectedOrigin, combinedAppVersion, daemonVersion);
                } else {
                  dismissDaemonUpdate(expectedOrigin, daemonVersion);
                }
              }}>
              {translate(locale, "update.later")}
            </Button>
          </div>
        </div>
      </Alert>}
    {daemonUpdate?.problem && <ProblemDisplay problem={daemonUpdate.problem} className="shrink-0 rounded-none border-x-0 border-t-0" />}
    {problem && <ProblemDisplay problem={problem} className="shrink-0 rounded-none border-x-0 border-t-0" />}
  </>;
}
