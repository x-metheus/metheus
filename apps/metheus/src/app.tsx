import { TooltipProvider } from "@/components/ui/tooltip";
import { QueryClient, QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { StrictMode, useEffect, useState, useSyncExternalStore } from "react";
import { createRoot } from "react-dom/client";
import { ProblemDisplay } from "./components/ProblemDisplay.tsx";
import { AgentDesktop } from "./components/AgentDesktop.tsx";
import { applicationMenuLabels } from "./lib/applicationMenu.ts";
import { connectionState, pairService, subscribeConnection } from "./lib/pairing.ts";
import { shellNotice, type ShellNotice } from "./lib/problems.ts";
import { getShell } from "./lib/shell.ts";
import { AppearanceProvider } from "./lib/appearance.tsx";
import { DisplayLanguageProvider, useDisplayLanguage } from "./lib/i18n/displayLanguage.tsx";
import "./index.css";

const queryClient = new QueryClient({
  defaultOptions: {
    queries: { retry: 1, staleTime: 5_000 },
  },
});

function Root() {
  const connection = useSyncExternalStore(subscribeConnection, connectionState);
  const queryClient = useQueryClient();
  const { locale } = useDisplayLanguage();
  const [menuProblem, setMenuProblem] = useState<ShellNotice>();
  const [pairingRequestProblem, setPairingRequestProblem] = useState<ShellNotice>();
  useEffect(() => { if (!connection.paired) queryClient.clear(); }, [connection.paired, queryClient]);
  useEffect(() => getShell().pairing.onRequest(request => {
    setPairingRequestProblem(undefined);
    void pairService(request);
  }, error => setPairingRequestProblem(shellNotice(error))), []);
  useEffect(() => {
    const menu = getShell().applicationMenu;
    if (!menu) return;
    let current = true;
    void menu.setLabels(applicationMenuLabels(locale)).then(
      () => { if (current) setMenuProblem(undefined); },
      error => { if (current) setMenuProblem(shellNotice(error, { code: "shell_application_menu_failed" })); },
    );
    return () => { current = false; };
  }, [locale]);
  return (
    <AppearanceProvider>
      <TooltipProvider>
        <AgentDesktop daemon={getShell().agentDaemon} paired={connection.paired} baseUrl={connection.serviceUrl}
          pairingError={connection.problem ?? pairingRequestProblem ?? connection.message}
          pairingPending={connection.pending} menuProblem={menuProblem} />
      </TooltipProvider>
    </AppearanceProvider>
  );
}

export function startApp(startupProblem?: ShellNotice): void {
  const languages = startupProblem ? navigator.languages : getShell().preferredLanguages;
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <DisplayLanguageProvider preferredLanguages={languages}>
          {startupProblem ? <ProblemDisplay problem={startupProblem} className="m-4 w-auto" /> : <Root />}
        </DisplayLanguageProvider>
      </QueryClientProvider>
    </StrictMode>,
  );
}
