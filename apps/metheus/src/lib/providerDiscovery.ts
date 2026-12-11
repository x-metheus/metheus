import { useEffect, useState } from "react";
import {
  agentDaemon,
  type ProviderConfiguration,
  type ProviderConnection,
} from "./agentDaemon.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { ProviderModels } from "./generated/daemonApi.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { problemFromError } from "./problems.ts";

const defaultDiscoveryDelayMs = 350;

export interface ProviderConnectionDraft {
  baseUrl: string;
  apiKey: string;
  omitStoredKey?: boolean;
}

type ModelDiscoveryOutcome =
  | { connection: ProviderConnectionDraft; models: string[] }
  | { connection: ProviderConnectionDraft; error: DisplayProblem };

interface ResolvedProviderConnection {
  baseUrl: string | undefined;
  authentication: ProviderConnection["authentication"];
  keyStored: boolean;
  ready: boolean;
  apiKeyInvalid: boolean;
}

type ProviderModelFetcher = (
  connection: ProviderConnection & { id?: string },
  signal: AbortSignal,
  scope: ConnectionScope,
) => Promise<ProviderModels>;

function apiRoot(value: string): string | undefined {
  try {
    const url = new URL(value.trim());
    if (
      (url.protocol === "https:" || url.protocol === "http:") &&
      !url.username &&
      !url.password &&
      !url.href.includes("?") &&
      !url.href.includes("#")
    ) {
      return url.href.replace(/\/+$/, "");
    }
  } catch {
    // An incomplete URL is normal while editing.
  }
  return undefined;
}

function resolveProviderConnection(
  draft: ProviderConnectionDraft,
  configuration: Pick<ProviderConfiguration, "baseUrl" | "hasApiKey"> | undefined,
): ResolvedProviderConnection {
  const baseUrl = apiRoot(draft.baseUrl);
  const keyStored = Boolean(configuration?.hasApiKey) && baseUrl === configuration?.baseUrl;
  const authentication: ProviderConnection["authentication"] =
    draft.apiKey || (keyStored && !draft.omitStoredKey) ? "apiKey" : "none";
  const apiKeyInvalid = draft.apiKey !== "" && !/^[!-~]+$/.test(draft.apiKey);
  const ready = baseUrl !== undefined && !apiKeyInvalid;
  return { baseUrl, authentication, keyStored, ready, apiKeyInvalid };
}

export function useProviderModelDiscovery(
  connection: ProviderConnectionDraft,
  configuration: Pick<ProviderConfiguration, "id" | "baseUrl" | "hasApiKey"> | undefined,
  options: {
    delayMs?: number;
    fetchModels?: ProviderModelFetcher;
    scope: ConnectionScope;
  },
) {
  const { delayMs = defaultDiscoveryDelayMs, fetchModels = agentDaemon.providerModels, scope } = options;
  const [discovery, setDiscovery] = useState<ModelDiscoveryOutcome>();
  const resolved = resolveProviderConnection(connection, configuration);
  const { baseUrl, authentication, ready } = resolved;
  const { apiKey } = connection;
  const id = configuration?.id;

  useEffect(() => {
    if (!ready || !baseUrl) return;
    const controller = new AbortController();
    const lookup = window.setTimeout(async () => {
      try {
        const listing = await fetchModels(
          { baseUrl, authentication, ...(apiKey ? { apiKey } : {}), ...(id ? { id } : {}) },
          controller.signal,
          scope,
        );
        if (!controller.signal.aborted) setDiscovery({ connection, models: listing.models });
      } catch (error) {
        if (!controller.signal.aborted) {
          setDiscovery({
            connection,
            error: problemFromError(error),
          });
        }
      }
    }, delayMs);
    return () => {
      window.clearTimeout(lookup);
      controller.abort();
    };
  }, [ready, baseUrl, authentication, apiKey, id, connection, delayMs, fetchModels, scope]);

  const result = discovery?.connection === connection ? discovery : undefined;
  const models = result && "models" in result ? result.models : [];
  const error: DisplayProblem | undefined = resolved.apiKeyInvalid
    ? { code: "provider_api_key_invalid", field: "apiKey" }
    : result && "error" in result ? result.error : undefined;
  const loading = ready && !result;

  return {
    ...resolved,
    result,
    models,
    error,
    loading,
  };
}
