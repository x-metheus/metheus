import { agentDaemon, type McpApp, type McpAppUpdate } from "./agentDaemon.ts";
import { catalogs, translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import type { ShellProblemBody } from "./problems.ts";
import { getShell } from "./shell.ts";

type Connection = Pick<McpAppUpdate, "endpoint" | "authentication"> & { account: string };
export type McpAppDraft = Omit<McpAppUpdate, "account" | "credential"> & Connection & { credential: string };

export function changeMcpConnection(draft: McpAppDraft, change: Partial<Connection>): McpAppDraft {
  return { ...draft, ...change, credential: "" };
}

export function mcpAppUpdate({ name, description, endpoint, account, authentication, credential, permission }: McpAppDraft): McpAppUpdate {
  const token = credential.trim();
  return {
    name: name.trim(), description: description.trim(), endpoint: endpoint.trim(), account: account.trim() || null,
    authentication, permission,
    ...(authentication === "bearer" && token ? { credential: token } : {}),
  };
}

export async function authorizeMcpApp(daemon: string, app: McpApp, connection: string | undefined, signal: AbortSignal): Promise<DisplayProblem | undefined> {
  const shell = getShell();
  const usesRelay = app.official?.authorizationMode === "loopback" && new URL(daemon).protocol === "https:";
  const relay = usesRelay ? shell.mcpOAuth : undefined;
  if (usesRelay && !relay) {
    throw { code: "shell_mcp_callback_failed", message: "The desktop authorization callback is unavailable" } satisfies ShellProblemBody;
  }
  let listener: Awaited<ReturnType<NonNullable<typeof relay>["prepare"]>> | undefined;
  let attempt: string | undefined;
  let complete = false;
  const cancelListener = () => { if (listener) void relay?.cancel(listener.id).catch(() => undefined); };
  signal.addEventListener("abort", cancelListener, { once: true });
  try {
    listener = await relay?.prepare();
    signal.throwIfAborted();
    const start = await agentDaemon.startMcpAuthorization(daemon, app.id, connection, listener?.redirectUri, signal);
    attempt = start.id;
    signal.throwIfAborted();
    await shell.browser.open(start.authorizationUrl);
    if (listener && relay) {
      const query = await relay.receive(listener.id);
      await agentDaemon.submitMcpAuthorizationCallback(daemon, attempt, query, signal);
    }
    for (;;) {
      const result = await agentDaemon.mcpAuthorization(daemon, attempt, signal);
      if (result.status === "connected") {
        complete = true;
        return;
      }
      if (result.status !== "pending") return result.problem;
      await new Promise(resolve => setTimeout(resolve, 1000));
      signal.throwIfAborted();
    }
  } finally {
    signal.removeEventListener("abort", cancelListener);
    cancelListener();
    if (attempt && !complete) void agentDaemon.cancelMcpAuthorization(daemon, attempt).catch(() => undefined);
  }
}

export function mcpCategory(app: McpApp): string {
  return app.official?.category ?? "Custom";
}

type CatalogKey = keyof typeof catalogs.en;
type McpMetadataKey = Extract<CatalogKey, `mcpStore.category.${string}` | `mcpStore.description.${string}`>;

function isMcpMetadataKey(key: `mcpStore.category.${string}` | `mcpStore.description.${string}`): key is McpMetadataKey {
  return Object.hasOwn(catalogs.en, key);
}

export function mcpCategoryLabel(locale: Locale, category: string): string {
  const key = `mcpStore.category.${category}` as const;
  return isMcpMetadataKey(key) ? translate(locale, key) : category;
}

export function mcpAppDescription(locale: Locale, app: McpApp): string {
  if (!app.official) return app.description;
  const key = `mcpStore.description.${app.official.serviceId}` as const;
  return isMcpMetadataKey(key) ? translate(locale, key) : app.description;
}

export function mcpAppKindKey(app: McpApp) {
  return app.official ? "mcpStore.officialMcp" : "mcpStore.customMcp";
}

export function filterMcpApps(apps: McpApp[], search: string, connectedOnly: boolean, category = "", locale: Locale = "en"): McpApp[] {
  const query = search.trim().toLocaleLowerCase(locale);
  return apps.filter(app => (!connectedOnly || app.status === "connected") && (!category || mcpCategory(app) === category) && [
    app.name, app.description, app.account, app.endpoint, mcpCategory(app), translate("en", mcpAppKindKey(app)),
    mcpAppDescription(locale, app), mcpCategoryLabel(locale, mcpCategory(app)), translate(locale, mcpAppKindKey(app)),
    ...(app.connections ?? []).map(connection => connection.account),
  ].some(value => value?.toLocaleLowerCase(locale).includes(query)));
}
