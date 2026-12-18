import { infiniteQueryOptions, queryOptions, skipToken, type InfiniteData, type QueryClient, type QueryFilters } from "@tanstack/react-query";
import { agentDaemon, probePairedDaemonProtocol, type LibrarySearch } from "./agentDaemon.ts";
import { loadLibraryPreview, type LibrarySource } from "./botLibrary.ts";
import { waitFor } from "./daemonIpc.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { Bot, LibraryChanged, LibraryPage, McpApp, TranscriptionRequest } from "./generated/daemonApi.ts";
import { isCurrentConnection } from "./pairing.ts";

const mcpAppsKey = ["mcp-apps"] as const;
const librariesKey = (scope: ConnectionScope) => ["bot-library", scope] as const;

export function refreshBotLibraries(client: QueryClient, scope: ConnectionScope, change?: LibraryChanged | string) {
  if (!isCurrentConnection(scope)) return;
  const botId = typeof change === "string" ? change : change?.bot_id;
  const filters: QueryFilters = {
    queryKey: botId ? [...librariesKey(scope), botId] : librariesKey(scope),
    predicate: ({ queryKey }) => {
      // Only paginated lists carry a snapshot revision. Recheck open document views.
      if (typeof change !== "object" || typeof queryKey[3] === "string") return true;
      const data = client.getQueryData<InfiniteData<LibraryPage>>(queryKey);
      return !data || data.pages.some(page => page.library_revision < change.library_revision);
    },
  };
  // Even adjacent revisions carry no item data. Restart a pending first read
  // so a snapshot taken before this commit cannot win a race with the refetch.
  void client.cancelQueries(filters, { silent: true });
  return client.invalidateQueries(filters);
}

export function retainBotLibraries(client: QueryClient, scope: ConnectionScope, bots: Bot[]) {
  const live = new Set(bots.map(bot => bot.id));
  client.removeQueries({
    queryKey: librariesKey(scope),
    predicate: ({ queryKey }) => typeof queryKey[2] === "string" && !live.has(queryKey[2]),
  });
}

// The workspace owns a separate QueryClient for each origin and connection generation.
export const daemonQueries = {
  settings: (scope: ConnectionScope) => queryOptions({
    queryKey: ["agent-settings"] as const,
    queryFn: ({ signal }) => agentDaemon.settings(signal, scope),
    refetchInterval: 30_000,
    refetchIntervalInBackground: false,
  }),
  providerConfigurations: (scope: ConnectionScope) => queryOptions({
    queryKey: ["provider-configurations"] as const,
    queryFn: ({ signal }) => agentDaemon.providerConfigurations(signal, scope),
  }),
  protocol: (scope: ConnectionScope) => queryOptions({
    queryKey: ["daemon-protocol"] as const,
    queryFn: ({ signal }) => probePairedDaemonProtocol(signal, scope),
    retry: (attempt, error) => attempt === 0 && !(error instanceof ProtocolMismatch),
  }),
  update: (scope: ConnectionScope) => queryOptions({
    queryKey: ["daemon-update"] as const,
    queryFn: ({ signal }) => agentDaemon.updateStatus(scope, signal),
    retry: false,
  }),
  spaces: (scope: ConnectionScope) => queryOptions({
    queryKey: ["agent-spaces"] as const,
    queryFn: ({ signal }) => agentDaemon.spaces(signal, scope),
  }),
  bots: (scope: ConnectionScope, onLoaded?: (bots: Bot[]) => void) => queryOptions({
    queryKey: ["agent-bots"] as const,
    queryFn: async ({ signal }) => {
      const bots = await agentDaemon.bots(signal, scope);
      if (!signal.aborted) onLoaded?.(bots);
      return bots;
    },
  }),
  botPermissions: (scope: ConnectionScope) => queryOptions({
    queryKey: ["bot-permissions"] as const,
    queryFn: ({ signal }) => agentDaemon.botPermissions(signal, scope),
  }),
  transcriptionStatus: (scope: ConnectionScope, botId: string, id: string) => queryOptions({
    queryKey: [...librariesKey(scope), botId, "transcription", id] as const,
    queryFn: ({ signal }) => agentDaemon.transcriptionStatus(botId, id, signal, scope),
    gcTime: 0, retry: false, networkMode: "always",
  }),
  transcriptionPlan: (scope: ConnectionScope, botId: string, id: string, input: TranscriptionRequest | undefined) => queryOptions({
    queryKey: [...librariesKey(scope), botId, "plan", id, input] as const,
    queryFn: input ? ({ signal }) => agentDaemon.transcriptionPlan(botId, id, input, signal, scope) : skipToken,
    gcTime: 0, retry: false, networkMode: "always",
  }),
  libraryPreview: (scope: ConnectionScope, botId: string, source: LibrarySource) => queryOptions({
    queryKey: [...librariesKey(scope), botId, "preview", source] as const,
    queryFn: ({ signal }) => loadLibraryPreview(scope, botId, source, signal),
    gcTime: 0, retry: false, networkMode: "always",
  }),
  library: (scope: ConnectionScope, botId: string,
    search: LibrarySearch = { filter: "all", query: "" }) => infiniteQueryOptions({
    queryKey: [...librariesKey(scope), botId, search] as const,
    // TanStack stores each cursor in pageParams and rebuilds the chain on refetch.
    initialPageParam: null as string | null,
    queryFn: async ({ signal, pageParam }) => {
      if (search.query && !pageParam) await waitFor(200, signal);
      signal.throwIfAborted();
      return agentDaemon.library(botId, signal, scope, search, pageParam);
    },
    getNextPageParam: page => page.next_cursor,
    retry: false,
    refetchOnMount: "always",
  }),
  scheduledTasks: (scope: ConnectionScope, botId: string) => queryOptions({
    queryKey: ["scheduled-tasks", botId] as const,
    queryFn: ({ signal }) => agentDaemon.scheduledTasks(botId, signal, scope),
  }),
  vault: (scope: ConnectionScope) => queryOptions({
    queryKey: ["credential-vault"] as const,
    queryFn: ({ signal }) => agentDaemon.vaultCredentials(signal, scope),
    refetchOnMount: "always",
  }),
  credentialBindings: (scope: ConnectionScope, hosts: string[]) => queryOptions({
    queryKey: ["credential-request-host-bindings", hosts] as const,
    queryFn: ({ signal }) => agentDaemon.validateCredentialBindings(hosts, signal, scope),
    retry: false,
  }),
  mcpApps: (scope: ConnectionScope) => queryOptions({
    queryKey: mcpAppsKey,
    queryFn: ({ signal }) => agentDaemon.mcpApps(signal, scope),
    refetchOnMount: "always",
  }),
  mcpApp: (scope: ConnectionScope, id: string | undefined, onLoaded?: (app: McpApp) => void) => queryOptions({
    queryKey: [...mcpAppsKey, id] as const,
    queryFn: id === undefined ? skipToken : async ({ signal }) => {
      const app = await agentDaemon.mcpApp(id, signal, scope);
      if (!signal.aborted) onLoaded?.(app);
      return app;
    },
    staleTime: 0,
    retry: false,
    refetchOnMount: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  }),
};
