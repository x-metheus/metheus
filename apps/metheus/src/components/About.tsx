import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useEffect, useState, useSyncExternalStore } from "react";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { setAboutOpen, useAppUi } from "../lib/appUiStore.ts";
import { checkForAppUpdate, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { ProtocolMismatch, protocolMismatch, subscribeProtocolMismatch } from "../lib/daemonProtocol.ts";
import { commands, type LogFolder, type UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { connectionState, isCurrentConnection, subscribeConnection } from "../lib/pairing.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";
import { CopyDiagnostics } from "./CopyDiagnostics.tsx";

export function AboutLink() {
  const { locale } = useDisplayLanguage();
  return <Button type="button" variant="link" size="sm" aria-haspopup="dialog" onClick={() => setAboutOpen(true)}>
    {translate(locale, "about.title")}
  </Button>;
}

export function AboutDialog({ appVersion }: { appVersion: string }) {
  const { locale } = useDisplayLanguage();
  const open = useAppUi(state => state.aboutOpen);
  return <Dialog open={open} onOpenChange={setAboutOpen}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto" closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{translate(locale, "native.menu.about")}</DialogTitle>
        <DialogDescription>{translate(locale, "about.appVersion", { version: appVersion })}</DialogDescription>
      </DialogHeader>
      {open && <DaemonVersion />}
      {open && <AboutUpdateControls />}
      {open && <AboutDiagnostics />}
    </DialogContent>
  </Dialog>;
}

function AboutDiagnostics() {
  const { connectionGeneration, paired, localDaemon } = useSyncExternalStore(subscribeConnection, connectionState);
  return <section key={connectionGeneration} className="grid gap-3 border-t pt-3">
    <CopyDiagnostics />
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

function AboutUpdateControls() {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<UpdateState>();
  const [requestProblem, setRequestProblem] = useState<DisplayProblem>();
  const [requestPending, setRequestPending] = useState(false);

  useEffect(() => watchAppUpdates(snapshot => {
    setState(snapshot);
    setRequestProblem(undefined);
  }, error => setRequestProblem(problemFromError(error))), []);

  async function check() {
    setRequestProblem(undefined);
    setRequestPending(true);
    try {
      await checkForAppUpdate();
    } catch (error) {
      setRequestProblem(problemFromError(error));
    } finally {
      setRequestPending(false);
    }
  }

  const activity = state?.activity;
  const ready = state?.ready;
  const problem = requestProblem ?? (activity?.kind === "error" ? problemFromError(activity.error) : undefined);
  let status: string | undefined;
  if (activity?.kind === "checking") status = translate(locale, "about.updateChecking");
  if (activity?.kind === "downloading") status = translate(locale, "about.updateDownloading", { version: activity.version });
  if (activity?.kind === "idle" && activity.checked && !ready) status = translate(locale, "about.updateUpToDate");
  const busy = requestPending || activity?.kind === "checking" || activity?.kind === "downloading";

  return <div className="grid gap-2">
    <div role="status" className="grid gap-1 text-sm text-muted-foreground empty:hidden">
      {status && <p>{status}</p>}
      {ready && <p>{translate(locale, "about.updateReady", { version: ready.version })}</p>}
    </div>
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <Button type="button" variant="outline" className="justify-self-start" disabled={busy || (!state && !problem)} onClick={check}>
      {translate(locale, "about.checkForUpdates")}
    </Button>
  </div>;
}

function DaemonVersion() {
  const connection = useSyncExternalStore(subscribeConnection, connectionState);
  const { serviceUrl, connectionGeneration, localDaemon, paired, problem } = connection;
  const mismatch = useSyncExternalStore(subscribeProtocolMismatch, () =>
    protocolMismatch(serviceUrl, connectionGeneration) ??
    (paired ? undefined : protocolMismatch(localDaemon.baseUrl, connectionGeneration)));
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
