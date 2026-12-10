import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { agentDaemon, DaemonError, type Provider, type ProviderConfigurations } from "./agentDaemon.ts";
import { daemonQueries } from "./daemonQueries.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { problemFromError } from "./problems.ts";
import { useMutationGuard } from "./useMutationGuard.ts";

export function useAgentSettings(scope: ConnectionScope, enabled = true) {
  return useQuery({ ...daemonQueries.settings(scope), enabled });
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
  const settingsKey = daemonQueries.settings(scope).queryKey;
  const providersKey = daemonQueries.providerConfigurations(scope).queryKey;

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
      client.setQueryData(providersKey, previous => previous && { ...previous, currentId: null });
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
  const [success, setSuccess] = useState<{ value: Success }>();
  const write = useMutationGuard();
  const save = useMutation({
    gcTime: 0,
    networkMode: "always",
    mutationFn: async ({ action, onSuccess, confirmed }: {
      action: (confirmed: boolean) => Promise<void>;
      onSuccess: (() => Success) | undefined;
      confirmed: boolean;
    }) => {
      await action(confirmed);
      return onSuccess?.();
    },
    onSuccess: value => {
      if (value !== undefined) setSuccess({ value });
      // Only a failed write needs to retain the action and its input for retry.
      save.reset();
    },
  });

  function run(
    action: (confirmed: boolean) => Promise<void>,
    onSuccess?: () => Success,
    confirmed = false,
  ) {
    if (disabled) return;
    void write.run(() => {
      setSuccess(undefined);
      return save.mutateAsync({ action, onSuccess, confirmed });
    });
  }

  let feedback: ProviderSaveFeedback<Success> | undefined;
  if (save.isError) {
    const { action, onSuccess, confirmed } = save.variables;
    feedback = { status: "error", ...providerWriteFailure(save.error, confirmed, next => run(action, onSuccess, next)) };
  } else if (success) {
    feedback = { status: "success", value: success.value };
  }

  return {
    busy: save.isPending,
    feedback,
    run,
    clearFeedback: () => { save.reset(); setSuccess(undefined); },
    clearError: () => { if (save.isError) save.reset(); },
  };
}
