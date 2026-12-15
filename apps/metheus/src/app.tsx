import { TooltipProvider } from "@/components/ui/tooltip";
import { Spinner } from "@/components/ui/spinner";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { StrictMode, useEffect, useEffectEvent, useLayoutEffect, useMemo, useState, useSyncExternalStore, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { AboutContext, AboutDialog } from "./components/About.tsx";
import { AppUpdateBanner } from "./components/AppUpdateBanner.tsx";
import { ConfirmDialog } from "./components/ConfirmDialog.tsx";
import { ProblemDisplay } from "./components/ProblemDisplay.tsx";
import { AgentDesktop, type DaemonReadiness } from "./components/AgentDesktop.tsx";
import { OnboardingShell } from "./components/OnboardingShell.tsx";
import { TitlebarDragRegion } from "./components/TitlebarDragRegion.tsx";
import { useDaemonUpdate } from "./hooks/use-daemon-update.ts";
import {
  getAutomaticUpdateChecks, openSettings, queueNotificationTarget, restoreAutomaticUpdateChecksPreference, restoreDismissedUpdatePreference, restoreMotionPreference,
  setAboutOpen, setOnboardingConnectionTab, setUiConnectionGeneration, useAppUi,
} from "./lib/appUiStore.ts";
import { syncAutomaticUpdateChecks } from "./lib/appUpdates.ts";
import { applicationMenuLabels } from "./lib/applicationMenu.ts";
import { daemonBootstrap, resultOf } from "./lib/daemonIpc.ts";
import { activeProtocolMismatch, subscribeProtocolMismatch } from "./lib/daemonProtocol.ts";
import { commands, events, type BootstrapState, type PairingDecision, type PendingPairingInfo } from "./lib/generated/bindings.ts";
import { desktopTimelineCache } from "./lib/indexedTimelineCache.ts";
import { subscribeNativeEvent } from "./lib/nativeEvents.ts";
import { connectionState, initializeConnection, isCurrentConnection, resolvePairingLink, subscribeConnection, subscribePairingRequests, watchConnection } from "./lib/pairing.ts";
import { translate } from "./lib/i18n/catalogs.ts";
import { problemFromError, shellNotice, type ShellNotice } from "./lib/problems.ts";
import { MotionProvider } from "./lib/MotionProvider.tsx";
import { useSyncAppearance } from "./lib/appearance.ts";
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
  const [workspaceActive, setWorkspaceActive] = useState(false);
  const settingsOpen = useAppUi(state => state.settings.open);
  const openAboutFromMenu = useEffectEvent(() => {
    if (workspaceActive && settingsOpen) openSettings("about");
    else setAboutOpen(true);
  });
  const [notificationOpenProblem, setNotificationOpenProblem] = useState<ShellNotice>();
  const [pairingRequestProblem, setPairingRequestProblem] = useState<ShellNotice>();
  const [link, setLink] = useState<PendingPairingInfo>();
  const [linksChecked, setLinksChecked] = useState(false);
  const [openingLink, setOpeningLink] = useState(false);
  const [daemonRecoveryStarts, setDaemonRecoveryStarts] = useState(0);
  const [daemonReadiness, setDaemonReadiness] = useState<DaemonReadiness>();
  const activeLink = link?.connectionGeneration === connection.connectionGeneration ? link : undefined;
  useSyncAppearance();
  useLayoutEffect(() => {
    void resultOf(commands.setNativeDisplayLanguage(locale)).catch(console.error);
  }, [locale]);
  useLayoutEffect(() => setUiConnectionGeneration(connection.connectionGeneration), [connection.connectionGeneration]);
  useEffect(() => watchConnection(error => setPairingRequestProblem(shellNotice(error))), []);
  useEffect(() => subscribeNativeEvent(events.deviceNotificationOpened, target => {
    if (isCurrentConnection(target.scope)) queueNotificationTarget(target.scope, target);
  }, error => setNotificationOpenProblem(shellNotice(error, { code: "shell_notification_failed" }))), []);
  useEffect(() => {
    if (!bootstrap.macos) return;
    return subscribeNativeEvent(events.aboutRequested, openAboutFromMenu,
      error => setMenuProblem(shellNotice(error, { code: "shell_application_menu_failed" })));
  }, [bootstrap.macos]);
  useEffect(() => subscribePairingRequests(request => {
    setPairingRequestProblem(undefined);
    setLink(request);
  }, error => {
    setPairingRequestProblem(shellNotice(error));
    setLinksChecked(true);
  }, () => setLinksChecked(true)), []);
  useEffect(() => {
    if (!activeLink || activeLink.requiresConfirmation || connection.pending || openingLink) return;
    if (!connection.paired) setOnboardingConnectionTab("remote");
    setLink(undefined);
    setOpeningLink(true);
    void resolvePairingLink(activeLink, "pair").finally(() => setOpeningLink(false));
  }, [activeLink, connection.paired, connection.pending, openingLink]);

  async function decide(request: PendingPairingInfo, decision: PairingDecision) {
    try { await resolvePairingLink(request, decision); }
    catch (error) {
      if (request.connectionGeneration === connectionState().connectionGeneration && problemFromError(error).code !== "desktop_connection_changed") {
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
  const checkingLinks = !linksChecked;
  const pairingFromLink = openingLink || activeLink !== undefined;
  const showLinkOnboarding = !connection.paired && (checkingLinks || pairingFromLink);
  const getMismatch = () => activeProtocolMismatch(connection.serviceUrl, connection.connectionGeneration,
    connection.paired ? undefined : connection.localDaemon.baseUrl);
  const mismatch = useSyncExternalStore(subscribeProtocolMismatch, getMismatch, getMismatch);
  const scope = useMemo(() => connection.paired
    ? { expectedOrigin: connection.serviceUrl, connectionGeneration: connection.connectionGeneration } : undefined,
  [connection.paired, connection.serviceUrl, connection.connectionGeneration]);
  const readyDaemon = daemonReadiness && isCurrentConnection(daemonReadiness.scope) ? daemonReadiness : undefined;
  const ownsManagedDaemon = readyDaemon?.managed ?? (connection.localDaemon.paired && connection.localDaemon.managed);
  const aboutOpen = useAppUi(state => state.aboutOpen || (state.settings.open && state.settings.section === "about"));
  const daemonUpdate = useDaemonUpdate(scope, readyDaemon !== undefined && !mismatch, aboutOpen);
  return (
    <AboutContext value={{ appVersion: bootstrap.appVersion, daemonUpdate, ownsManagedDaemon }}>
      <div className="flex h-full flex-col">
        <div className="flex shrink-0 flex-col titlebar-overlay:*:pl-22">
          <AppUpdateBanner
            daemonUpdate={daemonUpdate}
            protocolBlocked={!showLinkOnboarding && mismatch !== undefined}
            remoteScope={connection.localDaemon.paired ? undefined : scope}
            onDaemonStarted={() => setDaemonRecoveryStarts(count => count + 1)} />
        </div>
        <div className="relative min-h-0 flex-1 overflow-auto">
          {/* Covers setup screens. The workspace paints above it and has its own regions. */}
          <TitlebarDragRegion />
          {showLinkOnboarding
            ? <OnboardingShell step={1} title={translate(locale, "connection.title")}>
              <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
                <Spinner aria-hidden="true" /> {translate(locale, pairingFromLink ? "connection.pairingFromLink" : "connection.checkingLinks")}
              </p>
            </OnboardingShell>
            : <ConnectionWorkspace key={JSON.stringify([connection.paired ? connection.serviceUrl : null, connection.connectionGeneration])}
              daemon={connection.localDaemon} paired={connection.paired} baseUrl={connection.serviceUrl} macos={bootstrap.macos}
              connectionGeneration={connection.connectionGeneration} cacheReset={connection.cacheReset}
              daemonRecoveryStarts={daemonRecoveryStarts} onDaemonReadiness={setDaemonReadiness} onWorkspaceChange={setWorkspaceActive}
              pairingError={connection.problem ?? pairingRequestProblem}
              pairingPending={connection.pending} menuProblem={menuProblem} notificationOpenProblem={notificationOpenProblem} />}
        </div>
        {activeLink?.requiresConfirmation && <ConfirmDialog open onOpenChange={open => {
          if (!open) void decide(activeLink, "cancel");
        }} disabled={connection.pending} focusCancel
          title={translate(locale, "connection.switchTitle")}
          description={translate(locale, "connection.switchHint", { origin: activeLink.serviceUrl })}
          descriptionProps={{ className: "break-words" }}
          cancelLabel={translate(locale, "conversation.cancel")}
          confirmLabel={translate(locale, "connection.switchConfirm")}
          onConfirm={() => void decide(activeLink, "confirm_switch")} />}
        <AboutDialog />
      </div>
    </AboutContext>
  );
}

export async function startApp(): Promise<void> {
  const root = createRoot(document.getElementById("root")!);
  restoreMotionPreference();
  restoreDismissedUpdatePreference();
  restoreAutomaticUpdateChecksPreference();
  syncAutomaticUpdateChecks(getAutomaticUpdateChecks());
  let bootstrap: BootstrapState;
  try {
    bootstrap = await daemonBootstrap();
  } catch (error) {
    root.render(
      <DisplayLanguageProvider preferredLanguages={navigator.languages}>
        <MotionProvider>
          <TitlebarDragRegion />
          <div className="titlebar-overlay:pt-10">
            <AppUpdateBanner />
            <ProblemDisplay problem={shellNotice(error)} className="m-4 w-auto" />
          </div>
        </MotionProvider>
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
        <MotionProvider><TooltipProvider><Root bootstrap={bootstrap} /></TooltipProvider></MotionProvider>
      </DisplayLanguageProvider>
    </StrictMode>,
  );
}
