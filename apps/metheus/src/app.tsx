import { TooltipProvider } from "@/components/ui/tooltip";
import { QueryClient, QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { StrictMode, useEffect, useSyncExternalStore } from "react";
import { createRoot } from "react-dom/client";
import { AgentDesktop } from "./components/AgentDesktop.tsx";
import { applicationMenuLabels } from "./lib/applicationMenu.ts";
import { connectionState, pairService, subscribeConnection } from "./lib/pairing.ts";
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
  useEffect(() => { if (!connection.paired) queryClient.clear(); }, [connection.paired, queryClient]);
  useEffect(() => getShell().pairing.onRequest(request => { void pairService(request); }), []);
  useEffect(() => {
    const menu = getShell().applicationMenu;
    if (!menu) return;
    void menu.setLabels(applicationMenuLabels(locale)).catch(() => {
      console.warn("Could not update the application menu labels.");
    });
  }, [locale]);
  return (
    <AppearanceProvider>
      <TooltipProvider>
        <AgentDesktop daemon={getShell().agentDaemon} paired={connection.paired} baseUrl={connection.serviceUrl} pairingError={connection.message} />
      </TooltipProvider>
    </AppearanceProvider>
  );
}

export function startApp(): void {
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <DisplayLanguageProvider preferredLanguages={getShell().preferredLanguages}>
          <Root />
        </DisplayLanguageProvider>
      </QueryClientProvider>
    </StrictMode>,
  );
}
