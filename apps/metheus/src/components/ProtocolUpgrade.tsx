import { useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { appReleasesUrl, checkForAppUpdate, installAppUpdate, isAppUpdateIncompatible, readAppUpdateState, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { refreshDaemonHealthProtocol, type ProtocolMismatch } from "../lib/daemonProtocol.ts";
import { daemonUpdateManualHint, installDaemonUpdate } from "../lib/daemonUpdates.ts";
import { commands, type ReadyUpdate } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { AboutLink } from "./About.tsx";
import { CopyDiagnostics } from "./CopyDiagnostics.tsx";
import { DaemonUpdateConfirmation } from "./DaemonUpdateConfirmation.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ReportProblem } from "./ReportProblem.tsx";

export function ProtocolUpgrade({ mismatch, local, paired, checking, localError, retry, actions, shellProblems }: {
  mismatch: ProtocolMismatch;
  local: boolean;
  paired: boolean;
  checking: boolean;
  localError: DisplayProblem | undefined;
  retry: (signal?: AbortSignal) => Promise<number | void>;
  actions: ReactNode;
  shellProblems?: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus(); }, []);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<"connection.upgrade.checking" | "connection.upgrade.installing" | "daemonUpdate.installing" | number>();
  const [error, setError] = useState<DisplayProblem>();
  const problem = error ?? localError;
  const olderApp = mismatch.reason === "app-too-old";
  const scope = { expectedOrigin: mismatch.baseUrl, connectionGeneration: mismatch.connectionGeneration };
  const daemonUpdate = useQuery({
    queryKey: ["daemon-update", scope],
    queryFn: ({ signal }) => agentDaemon.updateStatus(scope, signal),
    enabled: paired && !olderApp,
    retry: false,
  });
  const daemonState = daemonUpdate.isError ? undefined : daemonUpdate.data?.state;
  const daemonTarget = daemonState?.kind === "ready" ? daemonState.version : undefined;
  const manualHint = (daemonState?.kind === "unavailable" ? daemonUpdateManualHint(daemonState.reason) : undefined) ??
    (local && !daemonState ? "connection.upgrade.localHint" : "connection.upgrade.remoteHint");
  const installController = useRef<AbortController>(null);
  useEffect(() => () => installController.current?.abort(), []);
  const retryDelay = useRef(2_000);
  const backgroundRetry = useEffectEvent(() => { void retry(); });
  useEffect(() => {
    if (!local || olderApp || checking || busy) return;
    const timer = setTimeout(() => {
      retryDelay.current = Math.min(retryDelay.current * 2, 30_000);
      backgroundRetry();
    }, retryDelay.current);
    return () => clearTimeout(timer);
  }, [local, olderApp, checking, busy, mismatch]);
  const [ready, setReady] = useState<ReadyUpdate | null>(null);
  useEffect(() => {
    if (!olderApp) return;
    return watchAppUpdates(state => setReady(state.ready), () => {});
  }, [olderApp]);
  const healthProbe = useRef<AbortController>(null);
  const [health, setHealth] = useState<{ mismatch: ProtocolMismatch; protocol: number }>();
  useEffect(() => {
    if (!olderApp) return;
    const controller = new AbortController();
    healthProbe.current = controller;
    const scope = { expectedOrigin: mismatch.baseUrl, connectionGeneration: mismatch.connectionGeneration };
    const receive = (protocol: number) => {
      if (!controller.signal.aborted) setHealth({ mismatch, protocol });
    };
    void refreshDaemonHealthProtocol(scope, controller.signal).then(receive, () => receive(mismatch.daemonVersion));
    return () => controller.abort();
  }, [olderApp, mismatch]);
  const checkingHealth = olderApp && health?.mismatch !== mismatch;
  const warning = olderApp && health?.mismatch === mismatch && isAppUpdateIncompatible(ready, health.protocol)
    ? translate(locale, "connection.upgrade.incompatibleUpdate") : undefined;
  const versions = new Intl.NumberFormat(locale, { useGrouping: false });

  async function openReleases() {
    setError(undefined);
    try { await resultOf(commands.openBrowser(appReleasesUrl)); }
    catch (cause) { setError(problemFromError(cause)); }
  }

  async function installDaemon(target: string) {
    if (installController.current || checking) return;
    const controller = new AbortController();
    installController.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(undefined);
    setStatus("daemonUpdate.installing");
    try {
      await installDaemonUpdate(scope, target, signal);
      const version = await retry(signal);
      if (!signal.aborted) {
        setStatus(version ?? undefined);
        void daemonUpdate.refetch();
      }
    } catch (cause) {
      if (!signal.aborted) {
        setStatus(undefined);
        setError(problemFromError(cause));
      }
    } finally {
      installController.current = null;
      if (!signal.aborted) setBusy(false);
    }
  }

  async function recover() {
    const signal = healthProbe.current?.signal;
    setBusy(true);
    setError(undefined);
    setStatus(undefined);
    try {
      if (!olderApp) {
        const version = await retry();
        if (version !== undefined) setStatus(version);
        if (paired) void daemonUpdate.refetch();
        return;
      }
      if (!signal || signal.aborted) return;
      let update = ready ?? (await readAppUpdateState()).ready;
      signal.throwIfAborted();
      if (!update) {
        setStatus("connection.upgrade.checking");
        await checkForAppUpdate();
        update = (await readAppUpdateState()).ready;
        signal.throwIfAborted();
      }
      if (!update) {
        setStatus(undefined);
        setError({ code: "shell_update_unavailable" });
        return;
      }
      const knownProtocol = health?.mismatch === mismatch ? health.protocol : mismatch.daemonVersion;
      const protocol = await refreshDaemonHealthProtocol(scope, signal).catch(cause => {
        if (signal.aborted || problemFromError(cause).code === "desktop_connection_changed") throw cause;
        return knownProtocol;
      });
      signal.throwIfAborted();
      setHealth({ mismatch, protocol });
      const incompatibleUpdate = isAppUpdateIncompatible(update, protocol);
      if (incompatibleUpdate && (!warning || ready?.version !== update.version || ready.minDaemonProtocol !== update.minDaemonProtocol)) {
        setReady(update);
        setStatus(undefined);
        return;
      }
      setStatus("connection.upgrade.installing");
      await installAppUpdate(update.version, locale, incompatibleUpdate ? warning : undefined);
      setStatus(undefined);
    } catch (cause) {
      if (!olderApp || !signal?.aborted) {
        setStatus(undefined);
        setError(problemFromError(cause));
      }
    } finally {
      setBusy(false);
    }
  }

  return <main className="grid min-h-full place-items-center bg-muted/35 p-4 sm:p-8">
    <Card className="w-full max-w-lg" aria-labelledby="upgrade-title">
      <CardHeader>
        <CardTitle><h1 ref={heading} id="upgrade-title" tabIndex={-1}>
          {translate(locale, olderApp ? "connection.upgrade.appTitle" : "connection.upgrade.daemonTitle")}
        </h1></CardTitle>
        <CardDescription role={warning ? "status" : undefined}>{warning ?? (olderApp
          ? translate(locale, "connection.upgrade.appHint")
          : daemonTarget ? translate(locale, "daemonUpdate.ready", { version: daemonTarget }) : translate(locale, manualHint))}</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <p className="break-all text-muted-foreground">{new URL(mismatch.baseUrl).host}</p>
        <dl className="grid grid-cols-[1fr_auto] gap-x-6 gap-y-1">
          <dt>Metheus</dt><dd>{translate(locale, "connection.upgrade.protocol", { version: versions.format(mismatch.appVersion) })}</dd>
          <dt>Agent Daemon</dt><dd>{translate(locale, "connection.upgrade.protocol", { version: versions.format(mismatch.daemonVersion) })}</dd>
        </dl>
        {(warning || (!olderApp && !daemonTarget)) && <Button type="button" variant="link" className="w-fit px-0" disabled={busy} onClick={() => void openReleases()}>
          {translate(locale, "connection.upgrade.viewReleases")}
        </Button>}
        {status !== undefined && <p role="status" className="text-muted-foreground">
          {typeof status === "number" ? translate(locale, "connection.upgrade.stillIncompatible", { version: versions.format(status) }) : translate(locale, status)}
        </p>}
        {problem && <ProblemDisplay problem={problem} />}
        {shellProblems}
        <CopyDiagnostics key={mismatch.connectionGeneration} protocolBlock={{ mismatch, local }} />
        <ReportProblem key={`report-${mismatch.connectionGeneration}`} protocolBlock={{ mismatch, local }} />
      </CardContent>
      <CardFooter className="flex flex-wrap gap-2">
        {!olderApp && daemonTarget ? <DaemonUpdateConfirmation key={daemonTarget} version={daemonTarget}
          label={translate(locale, "daemonUpdate.install")} onConfirm={() => void installDaemon(daemonTarget)}
          trigger={<Button type="button" disabled={busy || checking}>
            {busy && <Spinner data-icon="inline-start" />}
            {translate(locale, "daemonUpdate.install")}
          </Button>} /> : <Button disabled={busy || checking || checkingHealth} onClick={() => void recover()}>
          {(busy || checking || checkingHealth) && <Spinner data-icon="inline-start" />}
          {translate(locale, !olderApp ? "connection.upgrade.checkAgain" : ready ? "update.installAndRestart" : "connection.upgrade.checkUpdates")}
        </Button>}
        {actions}
        <AboutLink />
      </CardFooter>
    </Card>
  </main>;
}
