import { TooltipProvider } from "@/components/ui/tooltip";
import { AlertDialog, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { StrictMode, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { ProblemDisplay } from "./components/ProblemDisplay.tsx";
import { AgentDesktop } from "./components/AgentDesktop.tsx";
import { queueNotificationTarget, setUiConnectionGeneration } from "./lib/appUiStore.ts";
import { applicationMenuLabels } from "./lib/applicationMenu.ts";
import { daemonBootstrap, resultOf } from "./lib/daemonIpc.ts";
import { commands, events, type BootstrapState, type PairingDecision, type PendingPairingInfo } from "./lib/generated/bindings.ts";
import { desktopTimelineCache } from "./lib/indexedTimelineCache.ts";
import { subscribeNativeEvent } from "./lib/nativeEvents.ts";
import { connectionState, initializeConnection, resolvePairingLink, subscribeConnection, subscribePairingRequests, visibleConnectionScope, watchConnection } from "./lib/pairing.ts";
import { translate } from "./lib/i18n/catalogs.ts";
import { problemFromError, shellNotice, type ShellNotice } from "./lib/problems.ts";
import { AppearanceProvider } from "./lib/appearance.tsx";
import { DisplayLanguageProvider, useDisplayLanguage } from "./lib/i18n/displayLanguage.tsx";
import "./index.css";

function ConnectionWorkspace({ cacheReset, ...props }: ComponentProps<typeof AgentDesktop> & { cacheReset?: Promise<void> | undefined }) {
  // The origin and generation key also scopes settings queries and mutation state.
  const [client] = useState(() => new QueryClient({ defaultOptions: { queries: { retry: 1, staleTime: 5_000 } } }));
  const [cacheAvailable, setCacheAvailable] = useState(!cacheReset);
  useEffect(() => {
    let current = true;
    void cacheReset?.then(() => { if (current) setCacheAvailable(true); });
    return () => { current = false; client.clear(); };
  }, [cacheReset, client]);
  return <QueryClientProvider client={client}><AgentDesktop {...props} cacheAvailable={cacheAvailable} /></QueryClientProvider>;
}

function Root({ bootstrap }: { bootstrap: BootstrapState }) {
  const connection = useSyncExternalStore(subscribeConnection, connectionState);
  const { locale } = useDisplayLanguage();
  const [menuProblem, setMenuProblem] = useState<ShellNotice>();
  const [notificationOpenProblem, setNotificationOpenProblem] = useState<ShellNotice>();
  const [pairingRequestProblem, setPairingRequestProblem] = useState<ShellNotice>();
  const [link, setLink] = useState<PendingPairingInfo>();
  const cancel = useRef<HTMLButtonElement>(null);
  const activeLink = link?.connectionGeneration === connection.connectionGeneration ? link : undefined;
  useLayoutEffect(() => setUiConnectionGeneration(connection.connectionGeneration), [connection.connectionGeneration]);
  useEffect(() => watchConnection(error => setPairingRequestProblem(shellNotice(error))), []);
  useEffect(() => subscribeNativeEvent(events.deviceNotificationOpened, target => {
    const scope = visibleConnectionScope();
    if (scope) queueNotificationTarget(scope, target);
  }, error => setNotificationOpenProblem(shellNotice(error, { code: "shell_notification_failed" }))), []);
  useEffect(() => subscribePairingRequests(request => {
    setPairingRequestProblem(undefined);
    setLink(request);
  }, error => setPairingRequestProblem(shellNotice(error))), []);
  useEffect(() => {
    if (!activeLink || activeLink.requiresConfirmation || connection.pending) return;
    setLink(undefined);
    void resolvePairingLink(activeLink, "pair");
  }, [activeLink, connection.pending]);

  async function decide(request: PendingPairingInfo, decision: PairingDecision) {
    try { await resolvePairingLink(request, decision); }
    catch (error) {
      if (request.connectionGeneration === connectionState().connectionGeneration && problemFromError(error).code !== "shell_connection_changed") {
        setPairingRequestProblem(shellNotice(error));
      }
    }
    finally { setLink(current => current?.id === request.id ? undefined : current); }
  }
  useEffect(() => {
    if (!bootstrap.macos) return;
    let current = true;
    void resultOf(commands.setApplicationMenuLabels(applicationMenuLabels(locale))).then(
      () => { if (current) setMenuProblem(undefined); },
      error => { if (current) setMenuProblem(shellNotice(error, { code: "shell_application_menu_failed" })); },
    );
    return () => { current = false; };
  }, [bootstrap.macos, locale]);
  return (
    <AppearanceProvider>
      <TooltipProvider>
        <ConnectionWorkspace key={JSON.stringify([connection.paired ? connection.serviceUrl : null, connection.connectionGeneration])}
          daemon={connection.localDaemon} paired={connection.paired} baseUrl={connection.serviceUrl}
          connectionGeneration={connection.connectionGeneration} cacheReset={connection.cacheReset}
          pairingError={connection.problem ?? pairingRequestProblem}
          pairingPending={connection.pending} menuProblem={menuProblem} notificationOpenProblem={notificationOpenProblem} />
        {activeLink?.requiresConfirmation && <AlertDialog open onOpenChange={open => {
          if (!open && !connection.pending) void decide(activeLink, "cancel");
        }}>
          <AlertDialogContent initialFocus={cancel}>
            <AlertDialogHeader>
              <AlertDialogTitle>{translate(locale, "connection.switchTitle")}</AlertDialogTitle>
              <AlertDialogDescription className="break-words">
                {translate(locale, "connection.switchHint", { origin: activeLink.serviceUrl })}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <Button ref={cancel} variant="outline" disabled={connection.pending}
                onClick={() => void decide(activeLink, "cancel")}>{translate(locale, "conversation.cancel")}</Button>
              <Button disabled={connection.pending} onClick={() => void decide(activeLink, "confirm_switch")}>
                {translate(locale, "connection.switchConfirm")}
              </Button>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>}
      </TooltipProvider>
    </AppearanceProvider>
  );
}

export async function startApp(): Promise<void> {
  const root = createRoot(document.getElementById("root")!);
  let bootstrap: BootstrapState;
  try {
    bootstrap = await daemonBootstrap();
  } catch (error) {
    root.render(
      <DisplayLanguageProvider preferredLanguages={navigator.languages}>
        <ProblemDisplay problem={shellNotice(error)} className="m-4 w-auto" />
      </DisplayLanguageProvider>,
    );
    return;
  }
  const cacheReady = desktopTimelineCache.removeUnpairedDaemons(bootstrap.baseUrl ?? undefined).catch(error => {
    console.warn("Could not remove cached Conversations for unpaired daemons.", error);
  });
  initializeConnection(bootstrap, cacheReady);
  root.render(
    <StrictMode>
      <DisplayLanguageProvider preferredLanguages={bootstrap.preferredLanguages}>
        <Root bootstrap={bootstrap} />
      </DisplayLanguageProvider>
    </StrictMode>,
  );
}
