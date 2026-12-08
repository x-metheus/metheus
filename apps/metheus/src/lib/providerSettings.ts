import { queryOptions, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { agentDaemon, DaemonError, type Provider, type ProviderConfigurations } from "./agentDaemon.ts";
import type { ConnectionGeneration, ConnectionScope } from "./generated/bindings.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { problemFromError } from "./problems.ts";

export function agentSettingsKey(baseUrl: string, connectionGeneration: ConnectionGeneration) {
  return ["agent-settings", baseUrl, connectionGeneration] as const;
}

export function agentSettingsOptions(baseUrl: string, connectionGeneration: ConnectionGeneration) {
  return queryOptions({
    queryKey: agentSettingsKey(baseUrl, connectionGeneration),
    refetchInterval: 30_000,
    refetchIntervalInBackground: false,
    queryFn: ({ signal }) => agentDaemon.settings(signal, { expectedOrigin: baseUrl, connectionGeneration }),
  });
}

export function useAgentSettings(baseUrl: string, connectionGeneration: ConnectionGeneration, enabled = true) {
  return useQuery({ ...agentSettingsOptions(baseUrl, connectionGeneration), enabled });
}

export function providerConfigurationsKey({ expectedOrigin, connectionGeneration }: ConnectionScope) {
  return ["provider-configurations", expectedOrigin, connectionGeneration] as const;
}

export interface ProviderWriteFailure {
  problem: DisplayProblem;
  retry: () => void;
  confirm?: () => void;
}

export function providerWriteFailure(error: unknown, confirmed: boolean, retry: (confirmed: boolean) => void): ProviderWriteFailure {
  const requiresConfirmation = !confirmed && error instanceof DaemonError && error.code === "provider_switch_confirmation_required";
  return {
    problem: problemFromError(error),
    retry: () => retry(confirmed),
    ...(requiresConfirmation && { confirm: () => retry(true) }),
  };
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

export type ProviderSaveFeedback<Success> =
  | { status: "success"; value: Success }
  | ({ status: "error" } & ProviderWriteFailure);

/** Runs Provider Configuration writes with confirmation and retry state shared by Onboarding and Desktop Settings. */
export function useProviderSave<Success = void>(disabled = false) {
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<ProviderSaveFeedback<Success>>();

  async function run(
    action: (confirmed: boolean) => Promise<void>,
    onSuccess?: () => Success,
    confirmed = false,
  ) {
    if (disabled || busy) return;
    setBusy(true);
    setFeedback(undefined);
    try {
      await action(confirmed);
      const value = onSuccess?.();
      if (value !== undefined) setFeedback({ status: "success", value });
    } catch (error) {
      setFeedback({
        status: "error",
        ...providerWriteFailure(error, confirmed, next => void run(action, onSuccess, next)),
      });
    } finally {
      setBusy(false);
    }
  }

  function clearFeedback() {
    setFeedback(undefined);
  }

  function clearError() {
    setFeedback(current => current?.status === "error" ? undefined : current);
  }

  return { busy, feedback, run, clearFeedback, clearError };
}
