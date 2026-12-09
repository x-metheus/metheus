import { useEffect, useState } from "react";
import { Alert, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { dismissAppUpdate, useAppUi } from "../lib/appUiStore.ts";
import { installAppUpdate, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands, type UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function AppUpdateBanner({ onDaemonStarted }: { onDaemonStarted?: () => void } = {}) {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<UpdateState>();
  const [pending, setPending] = useState<"install" | "releaseNotes" | "retry" | "start" | "dismiss">();
  const [problem, setProblem] = useState<DisplayProblem>();
  const dismissed = useAppUi(state => state.dismissedUpdateVersion);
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
  const version = state?.ready?.version;
  const showReady = version && version !== dismissed && version !== failedVersion;
  const busy = pending !== undefined;
  return <>
    {recovery && <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="grid gap-1" role="status">
          {failedVersion && <AlertTitle>{translate(locale, "update.didNotApply", { version: failedVersion })}</AlertTitle>}
          {recovery.manualDaemonStopped && <AlertTitle>{translate(locale, "update.daemonStopped")}</AlertTitle>}
        </div>
        <div className="flex flex-wrap gap-2">
          {failedVersion && <Button type="button" size="sm" disabled={busy}
            onClick={() => void runAction("retry", () => installAppUpdate(failedVersion, locale))}>
            {pending === "retry" && <Spinner data-icon="inline-start" />} {translate(locale, "conversation.retry")}
          </Button>}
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
        <AlertTitle role="status">{translate(locale, "about.updateReady", { version })}</AlertTitle>
        <div className="flex flex-wrap gap-2">
          <Button type="button" size="sm" disabled={busy} onClick={() => void runAction("install", () => installAppUpdate(version, locale))}>
            {pending === "install" && <Spinner data-icon="inline-start" />} {translate(locale, "update.installAndRestart")}
          </Button>
          <Button type="button" size="sm" variant="outline" disabled={busy} onClick={() => void runAction("releaseNotes", () => {
            const releaseUrl = `https://github.com/x-metheus/metheus/releases/tag/app-v${encodeURIComponent(version)}`;
            return resultOf(commands.openBrowser(releaseUrl));
          })}>
            {translate(locale, "update.releaseNotes")}
          </Button>
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => {
            setProblem(undefined);
            dismissAppUpdate(version);
          }}>
            {translate(locale, "update.later")}
          </Button>
        </div>
      </div>
    </Alert>}
    {problem && <ProblemDisplay problem={problem} className="shrink-0 rounded-none border-x-0 border-t-0" />}
  </>;
}
