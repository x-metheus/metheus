import { queryOptions, useQuery } from "@tanstack/react-query";
import { agentDaemon } from "./agentDaemon.ts";
import type { ConnectionGeneration } from "./generated/bindings.ts";

export function agentSettingsKey(baseUrl: string, connectionGeneration: ConnectionGeneration) {
  return ["agent-settings", baseUrl, connectionGeneration] as const;
}

export function agentSettingsOptions(baseUrl: string, connectionGeneration: ConnectionGeneration) {
  return queryOptions({
    queryKey: agentSettingsKey(baseUrl, connectionGeneration),
    queryFn: ({ signal }) => agentDaemon.settings(signal, { expectedOrigin: baseUrl, connectionGeneration }),
  });
}

export function useAgentSettings(baseUrl: string, connectionGeneration: ConnectionGeneration, enabled = true) {
  return useQuery({ ...agentSettingsOptions(baseUrl, connectionGeneration), enabled });
}
