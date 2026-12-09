import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useEffect, useState, useSyncExternalStore } from "react";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { setAboutOpen, useAppUi } from "../lib/appUiStore.ts";
import { ProtocolMismatch, protocolMismatch, subscribeProtocolMismatch } from "../lib/daemonProtocol.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { connectionState, isCurrentConnection, subscribeConnection } from "../lib/pairing.ts";
import { problemFromError } from "../lib/problems.ts";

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
    </DialogContent>
  </Dialog>;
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
