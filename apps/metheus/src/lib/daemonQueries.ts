import { queryOptions, skipToken } from "@tanstack/react-query";
import { agentDaemon, probePairedDaemonProtocol } from "./agentDaemon.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { Bot, McpApp } from "./generated/daemonApi.ts";

const mcpAppsKey = ["mcp-apps"] as const;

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
