import { TooltipProvider } from "@/components/ui/tooltip";
import { QueryClient, QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { StrictMode, useEffect, useState, useSyncExternalStore } from "react";
import { createRoot } from "react-dom/client";
import { ProblemDisplay } from "./components/ProblemDisplay.tsx";
import { AgentDesktop } from "./components/AgentDesktop.tsx";
import { applicationMenuLabels } from "./lib/applicationMenu.ts";
import { daemonBootstrap, resultOf } from "./lib/daemonIpc.ts";
import { commands, type BootstrapState } from "./lib/generated/bindings.ts";
import { desktopTimelineCache } from "./lib/indexedTimelineCache.ts";
import { connectionState, initializeConnection, pairService, subscribeConnection, subscribePairingRequests } from "./lib/pairing.ts";
import { shellNotice, type ShellNotice } from "./lib/problems.ts";
import { AppearanceProvider } from "./lib/appearance.tsx";
import { DisplayLanguageProvider, useDisplayLanguage } from "./lib/i18n/displayLanguage.tsx";
import "./index.css";

const queryClient = new QueryClient({
  defaultOptions: {
    queries: { retry: 1, staleTime: 5_000 },
  },
});

function Root({ bootstrap }: { bootstrap: BootstrapState }) {
  const connection = useSyncExternalStore(subscribeConnection, connectionState);
  const queryClient = useQueryClient();
  const { locale } = useDisplayLanguage();
  const [menuProblem, setMenuProblem] = useState<ShellNotice>();
  const [pairingRequestProblem, setPairingRequestProblem] = useState<ShellNotice>();
  useEffect(() => { if (!connection.paired) queryClient.clear(); }, [connection.paired, queryClient]);
  useEffect(() => subscribePairingRequests(request => {
    setPairingRequestProblem(undefined);
    void pairService(request);
  }, error => setPairingRequestProblem(shellNotice(error))), []);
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
        <AgentDesktop daemon={bootstrap.localDaemon} paired={connection.paired} baseUrl={connection.serviceUrl}
          pairingError={connection.problem ?? pairingRequestProblem}
          pairingPending={connection.pending} menuProblem={menuProblem} />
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
  initializeConnection(bootstrap);
  void desktopTimelineCache.removeUnpairedDaemons(bootstrap.baseUrl ?? undefined).catch(error => {
    console.warn("Could not remove cached Conversations for unpaired daemons.", error);
  });
  root.render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <DisplayLanguageProvider preferredLanguages={bootstrap.preferredLanguages}>
          <Root bootstrap={bootstrap} />
        </DisplayLanguageProvider>
      </QueryClientProvider>
    </StrictMode>,
  );
}
