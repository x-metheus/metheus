import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldLabel } from "@/components/ui/field";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/switch";
import { createContext, useContext, useEffect, useState, useSyncExternalStore } from "react";
import type { DaemonUpdate } from "../hooks/use-daemon-update.ts";
import { agentDaemon, type DaemonUpdateStatus } from "../lib/agentDaemon.ts";
import { setAboutOpen, setAutomaticUpdateChecks, useAppUi } from "../lib/appUiStore.ts";
import { checkForAppUpdate, installAppUpdate, syncAutomaticUpdateChecks, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { activeProtocolMismatch, ProtocolMismatch, subscribeProtocolMismatch } from "../lib/daemonProtocol.ts";
import { daemonUpdateManualHint } from "../lib/daemonUpdates.ts";
import { commands, type LogFolder, type UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { connectionState, isCurrentConnection, subscribeConnection } from "../lib/pairing.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";
import { CopyDiagnostics } from "./CopyDiagnostics.tsx";
import { DaemonUpdateInstallButton } from "./DaemonUpdateConfirmation.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ReportProblem } from "./ReportProblem.tsx";
import { UpdateInstallActions, useRemoteUpdateWarning } from "./UpdateInstallActions.tsx";

export function AboutLink() {
  const { locale } = useDisplayLanguage();
  return <Button type="button" variant="link" size="sm" aria-haspopup="dialog" onClick={() => setAboutOpen(true)}>
    {translate(locale, "onboarding.havingTrouble")}
  </Button>;
}

export const AboutContext = createContext<{
  appVersion: string;
  daemonUpdate: DaemonUpdate | undefined;
  ownsManagedDaemon: boolean;
} | null>(null);

export function AboutSettings() {
  const { locale } = useDisplayLanguage();
  return <div className="grid gap-4">
    <h2 id="settings-about" tabIndex={-1} className="text-xl font-semibold">{translate(locale, "native.menu.about")}</h2>
    <AboutContent />
  </div>;
}

export function AboutDialog() {
  const { locale } = useDisplayLanguage();
  const open = useAppUi(state => state.aboutOpen);
  return <Dialog open={open} onOpenChange={setAboutOpen}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto" closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{translate(locale, "native.menu.about")}</DialogTitle>
      </DialogHeader>
      {open && <AboutContent />}
    </DialogContent>
  </Dialog>;
}

function AboutContent() {
  const { locale } = useDisplayLanguage();
  const about = useContext(AboutContext);
  if (!about) throw new Error("AboutContent requires AboutContext");
  return <div className="grid gap-5">
    <section className="grid gap-3">
      <h3 id="about-app-updates" tabIndex={-1} className="font-medium">{translate(locale, "about.appUpdates")}</h3>
      <p className="text-sm text-muted-foreground">{translate(locale, "about.appVersion", { version: about.appVersion })}</p>
      <AboutUpdateControls />
    </section>
    <Separator />
    <section className="grid gap-3">
      <h3 className="font-medium">Agent Daemon</h3>
      <AboutDaemonUpdate update={about.daemonUpdate} ownsManagedDaemon={about.ownsManagedDaemon} />
    </section>
    <Separator />
    <AboutDiagnostics />
  </div>;
}

function AboutDiagnostics() {
  const { locale } = useDisplayLanguage();
  const { connectionGeneration, paired, localDaemon } = useSyncExternalStore(subscribeConnection, connectionState);
  return <section key={connectionGeneration} className="grid gap-3">
    <h3 id="about-diagnostics" tabIndex={-1} className="font-medium">{translate(locale, "about.diagnostics")}</h3>
    <CopyDiagnostics />
    <ReportProblem />
    <LogFolders localFolder={localDaemon.paired ? { kind: "local-daemon", connectionGeneration } : undefined}
      remote={paired && !localDaemon.paired} />
  </section>;
}

function LogFolders({ localFolder, remote }: { localFolder: LogFolder | undefined; remote: boolean }) {
  const { locale } = useDisplayLanguage();
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<DisplayProblem>();

  async function open(folder: LogFolder) {
    setBusy(true);
    setProblem(undefined);
    try {
      await resultOf(commands.openLogFolder(folder));
    } catch (error) {
      setProblem(problemFromError(error));
    } finally {
      setBusy(false);
    }
  }

  return <div className="grid gap-2">
    <div className="flex flex-wrap gap-2">
      <Button type="button" variant="outline" disabled={busy} onClick={() => void open({ kind: "app" })}>
        {translate(locale, "diagnostics.openLogFolder")}
      </Button>
      {localFolder && <Button type="button" variant="outline" disabled={busy} onClick={() => void open(localFolder)}>
        {translate(locale, "diagnostics.openDaemonLogFolder")}
      </Button>}
    </div>
    {remote && <p className="text-sm text-muted-foreground">{translate(locale, "diagnostics.remoteLogs")}</p>}
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
  </div>;
}

type UpdateAction = "check" | "install" | "upgradeInstructions";

function AboutUpdateControls() {
  const { locale } = useDisplayLanguage();
  const { paired, localDaemon, serviceUrl, connectionGeneration } = useSyncExternalStore(subscribeConnection, connectionState);
  const remoteScope = paired && !localDaemon.paired ? { expectedOrigin: serviceUrl, connectionGeneration } : undefined;
  const automaticUpdateChecks = useAppUi(state => state.automaticUpdateChecks);
  const [state, setState] = useState<UpdateState>();
  const [requestProblem, setRequestProblem] = useState<{ action: UpdateAction | "subscribe"; problem: DisplayProblem }>();
  const [requestPending, setRequestPending] = useState<UpdateAction>();

  useEffect(() => watchAppUpdates(snapshot => {
    setState(snapshot);
    setRequestProblem(current => current?.action === "install" || current?.action === "upgradeInstructions" ? current : undefined);
  }, error => setRequestProblem({ action: "subscribe", problem: problemFromError(error) })), []);

  async function runUpdate(action: UpdateAction, request: () => Promise<unknown>) {
    setRequestProblem(undefined);
    setRequestPending(action);
    try {
      await request();
    } catch (error) {
      setRequestProblem({ action, problem: problemFromError(error) });
    } finally {
      setRequestPending(undefined);
    }
  }

  const activity = state?.activity;
  const ready = state?.ready;
  const warning = useRemoteUpdateWarning(remoteScope, ready);
  const problem = requestProblem?.problem ?? (activity?.kind === "error" ? problemFromError(activity.error) : undefined);
  let status: string | undefined;
  if (activity?.kind === "checking") status = translate(locale, "about.updateChecking");
  if (activity?.kind === "downloading") status = translate(locale, "about.updateDownloading", { version: activity.version });
  if (activity?.kind === "up_to_date" && !ready) status = translate(locale, "about.updateUpToDate");
  const busy = requestPending !== undefined || activity?.kind === "checking" || activity?.kind === "downloading";

  return <div className="grid gap-2">
    <div role="status" className="grid gap-1 text-sm text-muted-foreground empty:hidden">
      {status && <p>{status}</p>}
      {ready && <p>{translate(locale, "about.updateReady", { version: ready.version })}</p>}
      {warning && <p>{warning.text}</p>}
    </div>
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <div className="flex flex-wrap gap-2">
      {ready && <UpdateInstallActions version={ready.version} warning={warning} label={translate(locale, "update.installAndRestart")}
        disabled={requestPending !== undefined} installing={requestPending === "install"}
        onInstall={confirmedWarning => void runUpdate("install", () => installAppUpdate(ready.version, locale, confirmedWarning))}
        onOpenRelease={url => void runUpdate("upgradeInstructions", () => resultOf(commands.openBrowser(url)))} />}
      <Button type="button" variant="outline" disabled={busy || (!state && !problem)} onClick={() => void runUpdate("check", checkForAppUpdate)}>
        {translate(locale, "about.checkForUpdates")}
      </Button>
    </div>
    <Field orientation="horizontal" className="mt-2 justify-between">
      <FieldLabel htmlFor="automatic-update-checks">{translate(locale, "about.automaticUpdateChecks")}</FieldLabel>
      <Switch id="automatic-update-checks" checked={automaticUpdateChecks} onCheckedChange={enabled => {
        setAutomaticUpdateChecks(enabled);
        syncAutomaticUpdateChecks(enabled);
      }} />
    </Field>
  </div>;
}

function daemonUpdateMessage(locale: Locale, state: DaemonUpdateStatus["state"], ownsManagedDaemon: boolean) {
  switch (state.kind) {
    case "idle": return translate(locale, "daemonUpdate.idle");
    case "downloading": return translate(locale, "daemonUpdate.downloading", { version: state.version });
    case "ready": return translate(locale, "daemonUpdate.bannerReady", { version: state.version });
    case "unavailable": {
      if (state.reason === "self_update_managed" && ownsManagedDaemon) return;
      return translate(locale, daemonUpdateManualHint(state.reason) ?? "connection.upgrade.remoteHint");
    }
  }
}

function AboutDaemonUpdate({ update, ownsManagedDaemon }: { update: DaemonUpdate | undefined; ownsManagedDaemon: boolean }) {
  const { locale } = useDisplayLanguage();
  const message = update?.installing ? translate(locale, "daemonUpdate.installing")
    : update?.status && daemonUpdateMessage(locale, update.status.state, ownsManagedDaemon);
  return <div className="grid gap-2">
    {update?.status
      ? <p role="status" className="text-sm text-muted-foreground">
        {translate(locale, "about.daemonVersion", { version: update.status.version })}
      </p>
      : <DaemonVersion />}
    {message && <p role="status" className="text-sm text-muted-foreground">{message}</p>}
    {update?.status?.state.kind === "ready" && <div>
      <DaemonUpdateInstallButton update={update} version={update.status.state.version} />
    </div>}
    {update?.problem && <ProblemDisplay problem={update.problem} />}
  </div>;
}

function DaemonVersion() {
  const connection = useSyncExternalStore(subscribeConnection, connectionState);
  const { serviceUrl, connectionGeneration, localDaemon, paired, problem } = connection;
  const mismatch = useSyncExternalStore(subscribeProtocolMismatch, () =>
    activeProtocolMismatch(serviceUrl, connectionGeneration, paired ? undefined : localDaemon.baseUrl));
  const unavailable = mismatch ? "protocol_version_mismatch" : !paired ? problem?.code ?? "device_pairing_required" : undefined;
  return <DaemonVersionStatus key={JSON.stringify([serviceUrl, connectionGeneration, unavailable])}
    baseUrl={serviceUrl} generation={connectionGeneration} unavailable={unavailable} />;
}

function DaemonVersionStatus({ baseUrl, generation, unavailable }: {
  baseUrl: string;
  generation: string;
  unavailable: string | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const [result, setResult] = useState<{ version: string } | { code: string }>();
  useEffect(() => {
    if (unavailable) return;
    const scope = { expectedOrigin: baseUrl, connectionGeneration: generation };
    const controller = new AbortController();
    const receive = (next: NonNullable<typeof result>) => {
      if (!controller.signal.aborted && isCurrentConnection(scope)) setResult(next);
    };
    void agentDaemon.diagnostics(controller.signal, scope).then(
      ({ buildVersion }) => receive({ version: buildVersion }),
      error => receive({ code: error instanceof ProtocolMismatch ? "protocol_version_mismatch" : problemFromError(error).code }),
    );
    return () => controller.abort();
  }, [baseUrl, generation, unavailable]);

  const code = unavailable ?? (result && "code" in result ? result.code : undefined);
  const message = code ? translate(locale, "about.daemonVersionUnavailable", { code })
    : result && "version" in result ? translate(locale, "about.daemonVersion", { version: result.version })
    : translate(locale, "about.daemonVersionLoading");
  return <p role="status" className="text-sm text-muted-foreground">{message}</p>;
}
