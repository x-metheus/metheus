import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldLabel } from "@/components/ui/field";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { useEffect, useState, useSyncExternalStore } from "react";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { setAboutOpen, setAutomaticUpdateChecks, useAppUi } from "../lib/appUiStore.ts";
import { checkForAppUpdate, installAppUpdate, syncAutomaticUpdateChecks, watchAppUpdates } from "../lib/appUpdates.ts";
import { ProtocolMismatch, protocolMismatch, subscribeProtocolMismatch } from "../lib/daemonProtocol.ts";
import type { UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { connectionState, isCurrentConnection, subscribeConnection } from "../lib/pairing.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";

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
    <DialogContent closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{translate(locale, "native.menu.about")}</DialogTitle>
        <DialogDescription>{translate(locale, "about.appVersion", { version: appVersion })}</DialogDescription>
      </DialogHeader>
      {open && <DaemonVersion />}
      {open && <AboutUpdateControls />}
    </DialogContent>
  </Dialog>;
}

type UpdateAction = "check" | "install";

function AboutUpdateControls() {
  const { locale } = useDisplayLanguage();
  const automaticUpdateChecks = useAppUi(state => state.automaticUpdateChecks);
  const [state, setState] = useState<UpdateState>();
  const [requestProblem, setRequestProblem] = useState<{ action: UpdateAction | "subscribe"; problem: DisplayProblem }>();
  const [requestPending, setRequestPending] = useState<UpdateAction>();

  useEffect(() => watchAppUpdates(snapshot => {
    setState(snapshot);
    setRequestProblem(current => current?.action === "install" ? current : undefined);
  }, error => setRequestProblem({ action: "subscribe", problem: problemFromError(error) })), []);

  async function runUpdate(action: UpdateAction, request: () => Promise<void>) {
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
  const problem = requestProblem?.problem ?? (activity?.kind === "error" ? problemFromError(activity.error) : undefined);
  let status: string | undefined;
  if (activity?.kind === "checking") status = translate(locale, "about.updateChecking");
  if (activity?.kind === "downloading") status = translate(locale, "about.updateDownloading", { version: activity.version });
  if (activity?.kind === "idle" && activity.checked && !ready) status = translate(locale, "about.updateUpToDate");
  const busy = requestPending !== undefined || activity?.kind === "checking" || activity?.kind === "downloading";

  return <div className="grid gap-2">
    <div role="status" className="grid gap-1 text-sm text-muted-foreground empty:hidden">
      {status && <p>{status}</p>}
      {ready && <p>{translate(locale, "about.updateReady", { version: ready.version })}</p>}
    </div>
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <div className="flex flex-wrap gap-2">
      {ready && <Button type="button" disabled={requestPending !== undefined} onClick={() => void runUpdate("install", () => installAppUpdate(ready.version, locale))}>
        {requestPending === "install" && <Spinner data-icon="inline-start" />} {translate(locale, "update.installAndRestart")}
      </Button>}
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
