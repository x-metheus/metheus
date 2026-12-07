import { useQueryClient } from "@tanstack/react-query";
import { agentDaemon, type Provider, type ProviderConfigurations } from "./agentDaemon.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import { agentSettingsKey } from "./useAgentSettings.ts";

export function providerConfigurationsKey({ expectedOrigin, connectionGeneration }: ConnectionScope) {
  return ["provider-configurations", expectedOrigin, connectionGeneration] as const;
}

export function useProviderWrites(scope: ConnectionScope) {
  const client = useQueryClient();
  const settingsKey = agentSettingsKey(scope.expectedOrigin, scope.connectionGeneration);
  const providersKey = providerConfigurationsKey(scope);

  async function applyConfigurations(saved: ProviderConfigurations) {
    await client.cancelQueries({ queryKey: providersKey });
    client.setQueryData(providersKey, saved);
    await client.invalidateQueries({ queryKey: settingsKey });
  }

  return {
    async saveBuiltIn(provider: Provider, model: string, apiKey: string, confirmed: boolean) {
      const saved = await agentDaemon.saveSettings({ provider, model, ...(apiKey ? { apiKey } : {}) }, confirmed, scope);
      await Promise.all([
        client.cancelQueries({ queryKey: settingsKey }),
        client.cancelQueries({ queryKey: providersKey }),
      ]);
      client.setQueryData(settingsKey, saved);
      client.setQueryData<ProviderConfigurations>(providersKey, previous => previous && { ...previous, currentId: null });
      void client.invalidateQueries({ queryKey: providersKey });
    },
    async saveCustom(configuration: Parameters<typeof agentDaemon.saveProviderConfiguration>[0],
      edit: Parameters<typeof agentDaemon.saveProviderConfiguration>[1], confirmed: boolean) {
      await applyConfigurations(await agentDaemon.saveProviderConfiguration(configuration, edit, confirmed, scope));
    },
    async activate(id: string, confirmed: boolean) {
      await applyConfigurations(await agentDaemon.activateProviderConfiguration(id, confirmed, scope));
    },
  };
}
