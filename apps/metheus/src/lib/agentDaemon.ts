import { maxMessageBytes, prepareAttachment, type AgentAttachment, type DraftAttachment } from "./agentAttachments.ts";
import type { CredentialRequest, CredentialResolution } from "./credentialRequests.ts";
import { connectionChanged, daemonBootstrap, withDaemonCancellation } from "./daemonIpc.ts";
import {
  isProtocolVersion, nativeProtocolMismatch, probeDaemonProtocol, protocolMismatch, protocolMismatchCode,
  reportProtocolMismatch,
} from "./daemonProtocol.ts";
import { commands, type ConnectionScope } from "./generated/bindings.ts";
import type { ProblemBody } from "./generated/problems.ts";
import { decodeProblem, problemFromError, ProblemError } from "./problems.ts";
import { deviceRevoked } from "./pairing.ts";
import { DaemonError, invalidDaemonResponse, readDaemonBody, readDaemonJson, serviceFetch } from "./serviceFetch.ts";
import { getShell } from "./shell.ts";

export interface AgentBot { id: string; name: string; duties: string | null; allowAutonomousTaskCreation: boolean }
export type BotUpdate = Partial<Pick<AgentBot, "name" | "allowAutonomousTaskCreation">>;
type QuestionOption = { id: string; label: string };
type QuestionPrompt = { id: string; prompt: string; required: boolean };
type ChoiceQuestion = QuestionPrompt & { options: readonly QuestionOption[]; other?: boolean };
export type BotQuestionPrompt = (ChoiceQuestion & { kind: "single" | "multiple" }) | (QuestionPrompt & { kind: "text" });
export type BotQuestion = { kind: "question"; id: string } & (
  | { question: ChoiceQuestion & { kind: "single" } }
  | { questions: readonly BotQuestionPrompt[] }
);
export interface BotCardPart {
  kind: "bot_card";
  id: string;
  summary: string;
  catalogVersion: number;
  messages: unknown[];
}
export type ReplyCard = BotQuestion | BotCardPart;
type CardLink = { messageId: number; cardId: string };
type SingleSelection = { questionId: string; optionId: string };
type ActionSelection = { componentId: string; itemIndex?: number };
export type BotCardValue = string | boolean | number | string[];
type ActionSubmission = ActionSelection & { values?: Record<string, BotCardValue> };
export type QuestionAnswer = { questionId: string; optionIds?: string[]; other?: string; text?: string };
export type CardResponseInput = { card: CardLink } & (
  | { selection: SingleSelection; answers?: never; action?: never }
  | { answers: QuestionAnswer[]; selection?: never; action?: never }
  | { action: ActionSubmission; selection?: never; answers?: never }
);
export type CardResponseRequest = CardResponseInput & { requestId: string };
export type CardResponse = { card: CardLink } & (
  | {
    selection: SingleSelection;
    enteredValues: Record<string, never>;
    botAuthored: { prompt: string; optionLabel: string };
  }
  | {
    selection: { questionId: string; optionIds: string[] }[];
    enteredValues: Record<string, { other: string } | { text: string }>;
    botAuthored: { questionId: string; prompt: string; optionLabels: string[] }[];
  }
  | {
    selection: ActionSelection;
    enteredValues: Record<string, { text: string } | { value: BotCardValue } | { added: string[]; removed: string[] }>;
    botAuthored: {
      actionName: string;
      label: string;
      context?: unknown;
      prefilledValues?: Record<string, BotCardValue>;
      fields?: Record<string, { label?: string; path?: string; optionLabels?: Record<string, string> }>;
    };
  }
);
export interface AgentMessage {
  id: number;
  role: "user" | "assistant";
  text: string;
  attachments?: AgentAttachment[];
  background?: true;
  cards?: ReplyCard[];
  cardResponse?: CardResponse;
}
export type CardOutcome = "pending" | "skipped" | CardResponse;
export interface CardState { cardId: string; outcome: CardOutcome }
export type ConversationItem = { position: string; settled: boolean } & (
  | { kind: "message"; message: AgentMessage; work?: AgentWork; cardStates?: CardState[]; questions?: CardState[] }
  | { kind: "approval"; approval: BotApproval }
  | { kind: "credential_request"; credentialRequest: CredentialRequest }
  | { kind: "tool"; tool: ToolProgress }
);
export interface ConversationTimelinePage {
  items: ConversationItem[];
  hasEarlier: boolean;
}
export interface ReplyFragment { turnId: string; text: string }
export interface ConversationSnapshot extends ConversationTimelinePage {
  bot: AgentBot;
  unsettled: ConversationItem[];
  work: AgentWork[];
  provisional: ReplyFragment[];
  cursor: string;
}
export type ScheduleRecurrence =
  | { kind: "daily"; time: string }
  | { kind: "weekdays"; days: number[]; time: string }
  | { kind: "monthly"; day: number; time: string }
  | { kind: "interval"; seconds: number };

export interface ScheduledTask {
  id: string;
  name: string;
  instructions: string;
  timeZone?: string;
  nextOccurrence: number | null;
  recurrence?: ScheduleRecurrence | null;
  trigger?:
    | { kind: "file_change"; path: string }
    | { kind: "webhook" }
    | { kind: "mcp_resource"; connection: string; uri: string };
  enabled?: boolean;
  running: boolean;
}
export interface WebhookSetup { path: string; token: string }
export type WorkStatus = "queued" | "running" | "waiting" | "completed" | "failed" | "interrupted";
export interface AgentWork { messageId: number; status: WorkStatus; reason?: string; problem?: ProblemBody | null }
export interface ToolProgress {
  id: string;
  name: string;
  status: "running" | "completed" | "failed" | "cancelled" | "interrupted";
  device?: string;
  reason?: string;
  problem?: ProblemBody;
  kind?: "precheck" | "scheduled_task" | "subagent";
  retry?: { desktop: boolean; outcomeUnknown: boolean };
  retryOf?: string;
  subagent?: true;
  credentialRecovery?: true;
}
export interface BotPermissionSettings {
  mode: "automatic_review" | "run_all";
  alwaysAsk: string[];
  allowWithoutAsking: string[];
}
export type McpPermission = "always_allow" | "automatic_review" | "requires_approval" | "blocked";
type McpStatus = "not_connected" | "connected" | "unavailable" | "authorization_required";
type McpIdentity = { accountId: string; accountName: string; accountEmail: string; workspaceId: string; workspaceName: string };
type McpTool = { name: string; description?: string; readOnly: boolean };
export interface McpConnection {
  id: string;
  account: string | null;
  identity?: McpIdentity;
  status: McpStatus;
  tools: McpTool[];
}
export interface McpApp {
  id: string;
  name: string;
  description: string;
  endpoint: string;
  account: string | null;
  authentication: "none" | "bearer" | "oauth";
  hasCredential: boolean;
  permission: McpPermission;
  status: McpStatus;
  tools: McpTool[];
  connectionCount?: number;
  official?: {
    serviceId: string;
    category: string;
    documentationUrl: string;
    setupProblem?: ProblemBody;
    authorizationMode?: "direct" | "loopback";
  };
  identity?: McpIdentity;
  connections?: McpConnection[];
}
export type McpAuthorization =
  | { status: "pending" }
  | { status: "connected" }
  | { status: "failed" | "denied"; problem: ProblemBody };
export type McpAppUpdate = Pick<McpApp, "name" | "description" | "endpoint" | "account" | "permission"> & {
  authentication: Exclude<McpApp["authentication"], "oauth">;
  credential?: string;
};
export type ApprovalDecision = "approve" | "deny";
export interface CredentialApprovalDetail {
  credentialLabels: string[];
  fieldNames: string[];
  method?: string;
  targetHost?: string;
  plaintextCommandAccess: boolean;
}
export interface BotApproval {
  id: string;
  bot: string;
  botName: string;
  target: string;
  tool: string;
  operation: string;
  status: "pending" | "allowed" | "denied" | "stale";
  reason: ProblemBody | string;
  resolution?: ProblemBody;
  credentialDetail?: CredentialApprovalDetail;
}
export type Provider = "openai" | "anthropic";
export interface AgentSettings {
  active: { provider: Provider | "custom"; name?: string; model: string; source: "saved" | "environment" } | null;
  storedCredentials: Record<Provider, boolean>;
  writable: boolean;
}

export type ProviderAuthentication = "apiKey" | "none";
export interface ProviderConfiguration {
  id: string;
  name: string;
  baseUrl: string;
  authentication: ProviderAuthentication;
  model: string;
  hasApiKey: boolean;
  revision: number;
}
export interface ProviderConfigurations {
  configurations: ProviderConfiguration[];
  currentId: string | null;
}
export interface ProviderConnection {
  baseUrl: string;
  authentication: ProviderAuthentication;
  apiKey?: string;
}

type ProviderConfigurationUpdate = ProviderConnection & Pick<ProviderConfiguration, "name" | "model">;

export type VaultCredentialKind = "api_token" | "login" | "custom";
export type VaultField = { name: string; label: string } & (
  | { secret: true; hasValue: boolean }
  | { secret: false; value?: string }
);
export interface VaultCredential {
  handle: string;
  revision: number;
  kind: VaultCredentialKind;
  name: string;
  description: string | null;
  allowedHosts: string[];
  requireApprovalOnUse: boolean;
  allowInQuery: boolean;
  fields: VaultField[];
  createdAt: string;
  updatedAt: string;
  lastUsedAt: string | null;
}
export type VaultCredentialUpdate = Pick<VaultCredential,
  "name" | "description" | "allowedHosts" | "requireApprovalOnUse" | "allowInQuery"
> & {
  kind?: VaultCredentialKind;
  revision?: number;
  fields: { name: string; label: string; value: string | null }[];
};

export { DaemonError } from "./serviceFetch.ts";

export class MessageSendUnconfirmed extends ProblemError {
  constructor(cause: unknown) {
    super({ code: "desktop_message_send_unconfirmed" }, undefined, { cause });
  }
}

export function isRetryableMessageSendError(error: unknown): boolean {
  if (!(error instanceof DaemonError)) return false;
  return error.status === undefined ? error.code === "shell_daemon_unreachable" : [408, 502, 504].includes(error.status);
}

const messageSendRetryDelays = [250, 500];

// SSE and attachment previews still use the legacy WebView transport.
async function legacyRequest(path: string, options: RequestInit = {}, daemon?: string): Promise<Response> {
  const { service, protocol } = getShell();
  const baseUrl = service.baseUrl();
  if (daemon !== undefined && baseUrl !== daemon) throw new DaemonError(undefined, { code: "desktop_connection_changed" });
  const mismatch = protocolMismatch(baseUrl);
  if (mismatch) throw mismatch;
  const token = service.deviceToken();
  const headers = new Headers(options.headers);
  if (token) {
    headers.set("Authorization", `Bearer ${token}`);
    headers.set(protocol.header, String(protocol.version));
  }
  if (options.body) headers.set("Content-Type", "application/json");
  const response = await serviceFetch(`${baseUrl}${path}`, { ...options, headers, redirect: "error", cache: "no-store" });
  if (response.ok) return response;
  if (response.status === 401 && (daemon === undefined || (service.baseUrl() === baseUrl && service.deviceToken() === token))) {
    deviceRevoked();
  }
  const json = await readDaemonJson<unknown>(response, options.signal);
  const body = typeof json === "object" && json !== null ? json as Record<string, unknown> : undefined;
  if (response.status === 409 && body?.code === protocolMismatchCode && isProtocolVersion(body.protocolVersion)
    && !options.signal?.aborted && service.baseUrl() === baseUrl && service.deviceToken() === token) {
    throw reportProtocolMismatch(baseUrl, body.protocolVersion);
  }
  const problem = decodeProblem(body);
  if (problem) throw new DaemonError(response.status, problem);
  throw invalidDaemonResponse(response);
}

type JsonRequestOptions = Pick<RequestInit, "method"> & { body?: string; signal?: AbortSignal };

async function pairedScope(expectedOrigin?: string): Promise<ConnectionScope> {
  const snapshot = await daemonBootstrap();
  if (!snapshot.paired || !snapshot.baseUrl || (expectedOrigin !== undefined && snapshot.baseUrl !== expectedOrigin)) {
    throw connectionChanged();
  }
  return { expectedOrigin: snapshot.baseUrl, connectionGeneration: snapshot.connectionGeneration };
}

async function checkActiveScope(scope: ConnectionScope) {
  const current = await daemonBootstrap();
  if (!current.paired || current.baseUrl !== scope.expectedOrigin || current.connectionGeneration !== scope.connectionGeneration) {
    throw connectionChanged();
  }
  return current;
}

async function request(path: string, options: JsonRequestOptions = {}, daemon?: string | ConnectionScope) {
  const { signal } = options;
  signal?.throwIfAborted();
  const scope = typeof daemon === "object" ? daemon : await pairedScope(daemon);
  const mismatch = protocolMismatch(scope.expectedOrigin);
  if (mismatch) throw mismatch;
  const response = await withDaemonCancellation(scope, signal, cancellationId => commands.daemonJsonRequest(scope, {
    method: options.method ?? "GET", path, body: options.body ?? null,
  }, cancellationId)).catch((cause: unknown) => {
    signal?.throwIfAborted();
    if (cause instanceof DaemonError) throw cause;
    throw new DaemonError(undefined, problemFromError(cause), { cause });
  });
  if (response.connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
  const { protocol } = await checkActiveScope(scope);
  signal?.throwIfAborted();
  const { outcome, status } = response;
  if (outcome.kind === "problem") {
    if (status === 401 && outcome.problem.code === "device_pairing_required") deviceRevoked(scope);
    throw new DaemonError(status, outcome.problem);
  }
  if (outcome.kind === "protocol_mismatch") {
    if (status === 409) throw reportProtocolMismatch(scope.expectedOrigin, outcome.protocolVersion, protocol.version);
    throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  }
  return response;
}

async function json<T>(path: string, options?: JsonRequestOptions, daemon?: string): Promise<T> {
  const { status, outcome } = await request(path, options, daemon);
  if (outcome.kind === "json") return outcome.body as T;
  throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
}

const botPath = (id: string) => `/bots/${encodeURIComponent(id)}`;
const attachmentPath = (botId: string, id: string) => `${botPath(botId)}/attachments/${encodeURIComponent(id)}`;
const providersPath = "/settings/providers";
const providerPath = (id: string) => `${providersPath}/${encodeURIComponent(id)}`;
const mcpAppsPath = "/settings/mcp";
const mcpAppPath = (id: string) => `${mcpAppsPath}/${encodeURIComponent(id)}`;
const mcpConnectionPath = (app: string, connection: string) => `${mcpAppPath(app)}/connections/${encodeURIComponent(connection)}`;
const mcpAuthorizationPath = (id: string) => `${mcpAppsPath}/authorization/${encodeURIComponent(id)}`;
const switchPath = (path: string, confirmed: boolean) => confirmed ? `${path}?confirmSwitch=true` : path;
const vaultPath = "/settings/credential-vault";
const vaultCredentialPath = (handle: string) => `${vaultPath}/${encodeURIComponent(handle)}`;

export const agentDaemon = {
  bots: (signal?: AbortSignal) => json<AgentBot[]>("/bots", signal ? { signal } : {}),
  create: (name: string) => json<AgentBot>("/bots", { method: "POST", body: JSON.stringify({ name }) }),
  conversation: (id: string, signal?: AbortSignal) => json<ConversationSnapshot>(botPath(id), signal ? { signal } : {}),
  timelinePage: (id: string, before: string, limit: number, signal: AbortSignal) =>
    json<ConversationTimelinePage>(`${botPath(id)}/timeline?${new URLSearchParams({ before, limit: String(limit) })}`, { signal }),
  updateBot: (id: string, update: BotUpdate) =>
    json<AgentBot>(botPath(id), { method: "PATCH", body: JSON.stringify(update) }),
  async remove(id: string) { await request(botPath(id), { method: "DELETE" }); },
  async send(id: string, text: string, selected: readonly DraftAttachment[]) {
    const scope = await pairedScope();
    const requestId = crypto.randomUUID();
    const attachments = selected.length ? await Promise.all(selected.map(prepareAttachment)) : undefined;
    await checkActiveScope(scope);
    const body = JSON.stringify({ text, requestId, attachments });
    if (attachments && new TextEncoder().encode(body).length > maxMessageBytes) {
      throw new ProblemError({ code: "desktop_message_too_large", params: { max_mib: maxMessageBytes / (1024 * 1024) } });
    }
    const path = `${botPath(id)}/messages`;
    for (let attempt = 0; ; attempt++) {
      try {
        await request(path, { method: "POST", body }, scope);
        return;
      } catch (error) {
        if (!isRetryableMessageSendError(error)) throw error;
        const delay = messageSendRetryDelays[attempt];
        if (delay === undefined) throw new MessageSendUnconfirmed(error);
        await new Promise<void>(resolve => setTimeout(resolve, delay));
        await checkActiveScope(scope).catch(() => { throw new MessageSendUnconfirmed(error); });
      }
    }
  },
  respondToCard: (id: string, response: CardResponseRequest) =>
    json<AgentMessage>(`${botPath(id)}/card-responses`, { method: "POST", body: JSON.stringify(response) }),
  scheduledTasks: (id: string, signal: AbortSignal) =>
    json<ScheduledTask[]>(`${botPath(id)}/scheduled-tasks`, { signal }),
  webhookSetup: (baseUrl: string, botId: string, taskId: string) =>
    json<WebhookSetup>(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}/webhook`, {}, baseUrl),
  async deleteScheduledTask(botId: string, taskId: string) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, { method: "DELETE" });
  },
  async toggleScheduledTask(botId: string, taskId: string, enabled: boolean) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, {
      method: "PATCH", body: JSON.stringify({ enabled }),
    });
  },
  attachment: (botId: string, id: string, signal: AbortSignal) => legacyRequest(attachmentPath(botId, id), { signal }),
  async saveAttachment(botId: string, id: string, filename: string) {
    const shell = getShell();
    const baseUrl = shell.service.baseUrl();
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) throw mismatch;
    const token = shell.service.deviceToken();
    try {
      return await shell.attachments.save(`${baseUrl}${attachmentPath(botId, id)}`, filename);
    } catch (error) {
      if (shell.service.baseUrl() === baseUrl && shell.service.deviceToken() === token) {
        const mismatch = nativeProtocolMismatch(error, baseUrl);
        if (mismatch) throw mismatch;
        if (decodeProblem(error)?.code === "device_pairing_required") deviceRevoked();
      }
      throw error;
    }
  },
  async retry(id: string, messageId: number) { await request(`${botPath(id)}/work/${messageId}/retry`, { method: "POST" }); },
  async retryTool(id: string, call: string) {
    await request(`${botPath(id)}/tools/${encodeURIComponent(call)}/retry`, { method: "POST" });
  },
  botPermissions: (signal: AbortSignal) => json<BotPermissionSettings>("/settings/bot-permissions", { signal }),
  saveBotPermissions: (permissions: BotPermissionSettings) => json<BotPermissionSettings>("/settings/bot-permissions", {
    method: "PUT", body: JSON.stringify(permissions),
  }),
  vaultCredentials: (daemon: string, signal: AbortSignal) => json<VaultCredential[]>(vaultPath, { signal }, daemon),
  saveVaultCredential: (daemon: string, update: VaultCredentialUpdate, handle?: string) =>
    json<VaultCredential>(handle ? vaultCredentialPath(handle) : vaultPath, {
      method: handle ? "PATCH" : "POST", body: JSON.stringify(update),
    }, daemon),
  async pendingCredentialRequests(daemon: string, signal: AbortSignal): Promise<CredentialRequest[]> {
    const bots = await json<AgentBot[]>("/bots", { signal }, daemon);
    const requests = await Promise.all(bots.map(async ({ id }) => {
      try {
        return await json<CredentialRequest[]>(`${botPath(id)}/credential-requests?status=pending`, { signal }, daemon);
      } catch (error) {
        if (error instanceof DaemonError && error.status === 404) return [];
        throw error;
      }
    }));
    return requests.flat();
  },
  pendingCredentialRecoveries: (daemon: string, signal: AbortSignal) =>
    json<CredentialRecovery[]>("/credential-recoveries", { signal }, daemon),
  validateCredentialBindings: (daemon: string, allowedHosts: string[], signal: AbortSignal) =>
    json<string[]>("/credential-requests/host-bindings", { method: "POST", body: JSON.stringify(allowedHosts), signal }, daemon),
  async resolveCredentialRequest(daemon: string, { bot, id }: Pick<CredentialRequest, "bot" | "id">, resolution: CredentialResolution) {
    await request(`${botPath(bot)}/credential-requests/${encodeURIComponent(id)}`, {
      method: "POST", body: JSON.stringify(resolution),
    }, daemon);
  },
  async removeVaultCredential(daemon: string, handle: string) {
    await request(vaultCredentialPath(handle), { method: "DELETE" }, daemon);
  },
  mcpApps: (daemon: string, signal: AbortSignal) => json<McpApp[]>(mcpAppsPath, { signal }, daemon),
  mcpApp: (daemon: string, id: string, signal: AbortSignal) => json<McpApp>(mcpAppPath(id), { signal }, daemon),
  createMcpApp: (daemon: string, app: McpAppUpdate) =>
    json<McpApp>(mcpAppsPath, { method: "POST", body: JSON.stringify(app) }, daemon),
  saveMcpApp: (daemon: string, id: string, app: McpAppUpdate) =>
    json<McpApp>(mcpAppPath(id), { method: "PUT", body: JSON.stringify(app) }, daemon),
  saveMcpPermissions: (daemon: string, id: string, permission: McpPermission) =>
    json<McpApp>(mcpAppPath(id), { method: "PATCH", body: JSON.stringify({ permission }) }, daemon),
  startMcpAuthorization: (daemon: string, app: string, connection: string | undefined, redirectUri: string | undefined, signal: AbortSignal) =>
    json<{ id: string; authorizationUrl: string }>(`${mcpAppPath(app)}/authorization`, {
      method: "POST", body: JSON.stringify({ connection, redirectUri }), signal,
    }, daemon),
  mcpAuthorization: (daemon: string, id: string, signal: AbortSignal) =>
    json<McpAuthorization>(mcpAuthorizationPath(id), { signal }, daemon),
  async submitMcpAuthorizationCallback(daemon: string, id: string, query: string, signal: AbortSignal) {
    await request(`${mcpAuthorizationPath(id)}/callback`, { method: "POST", body: JSON.stringify({ query }), signal }, daemon);
  },
  async cancelMcpAuthorization(daemon: string, id: string) {
    await request(mcpAuthorizationPath(id), { method: "DELETE" }, daemon);
  },
  async removeMcpApp(daemon: string, id: string) {
    await request(mcpAppPath(id), { method: "DELETE" }, daemon);
  },
  async removeMcpConnection(daemon: string, app: string, connection: string) {
    await request(mcpConnectionPath(app, connection), { method: "DELETE" }, daemon);
  },
  async respondApproval(id: string, approval: string, decision: ApprovalDecision) {
    await request(`${botPath(id)}/approvals/${encodeURIComponent(approval)}`, {
      method: "POST", body: JSON.stringify({ decision }),
    });
  },
  settings: () => json<AgentSettings>("/settings"),
  saveSettings: (settings: { provider: Provider; model: string; apiKey?: string }, confirmed = false) =>
    json<AgentSettings>(switchPath("/settings", confirmed), { method: "PUT", body: JSON.stringify(settings) }),
  providerConfigurations: (signal: AbortSignal) => json<ProviderConfigurations>(providersPath, { signal }),
  providerModels: (connection: ProviderConnection & { id?: string }, signal: AbortSignal) =>
    json<{ models: string[] }>(`${providersPath}/models`, { method: "POST", body: JSON.stringify(connection), signal }),
  saveProviderConfiguration: (configuration: ProviderConfigurationUpdate, edit?: Pick<ProviderConfiguration, "id" | "revision">, confirmed = false) =>
    json<ProviderConfigurations>(switchPath(edit ? providerPath(edit.id) : providersPath, confirmed), {
      method: edit ? "PUT" : "POST",
      body: JSON.stringify(edit ? { ...configuration, revision: edit.revision } : configuration),
    }),
  activateProviderConfiguration: (id: string, confirmed = false) =>
    json<ProviderConfigurations>(switchPath(`${providerPath(id)}/activate`, confirmed), { method: "POST" }),
};

type DurableConversationFrame = { id: string; event: string; data: unknown };
type ReplyFragmentFrame = { id?: never; event: "fragment" | "fragment_snapshot"; data: ReplyFragment };
type TransientTurnErrorFrame = { id?: never; event: "error"; data: unknown };
export type ConversationFrame = DurableConversationFrame | ReplyFragmentFrame | TransientTurnErrorFrame;
export interface CredentialRecovery { bot: string; botName: string; toolId: string }
export type DeviceNotification = { sequence: string; botName: string } & (
  | { kind: "credential_request_required"; bot: string; requestId: string }
  | { kind: "actionable_failure"; bot: string; toolId: string }
  | { kind: "background_result"; bot?: string; toolId?: never; summary?: string }
  | { kind: "actionable_failure" | "approval_required" | "desktop_approval_required"; bot?: string; toolId?: never }
);
export type ConversationSyncFrame =
  | { event: "device_notification"; data: DeviceNotification }
  | { event: "credential_request"; data: CredentialRequest }
  | { event: "caught_up" };

export async function followConversation(
  botId: string,
  cursor: string,
  signal: AbortSignal,
  connected: () => void,
  received: (frame: ConversationFrame) => void,
): Promise<void> {
  const baseUrl = getShell().service.baseUrl();
  const response = await legacyRequest(`${botPath(botId)}/events`, {
    headers: { "Last-Event-ID": cursor }, signal,
  }, baseUrl);
  await readConversationEvents(response, signal, {
    durable: { cursor, receive: received },
    connected,
    liveReply: received,
  });
}

export async function followConversationSync(
  baseUrl: string,
  signal: AbortSignal,
  received: (frame: ConversationSyncFrame) => void,
): Promise<void> {
  await probeDaemonProtocol(baseUrl, { signal });
  const response = await legacyRequest("/conversations/events", { signal }, baseUrl);
  await readConversationEvents(response, signal, {
    caughtUp: () => received({ event: "caught_up" }),
    credentialRequest: data => received({ event: "credential_request", data }),
    notification: data => received({ event: "device_notification", data }),
  });
}

async function readConversationEvents(
  response: Response,
  signal: AbortSignal,
  { durable, connected, liveReply, caughtUp, notification, credentialRequest }: {
    durable?: { cursor: string; receive: (frame: DurableConversationFrame) => void };
    connected?: () => void;
    liveReply?: (frame: ReplyFragmentFrame | TransientTurnErrorFrame) => void;
    caughtUp?: () => void;
    notification?: (data: DeviceNotification) => void;
    credentialRequest?: (data: CredentialRequest) => void;
  },
): Promise<void> {
  if (!response.body || !response.headers.get("content-type")?.startsWith("text/event-stream")) {
    throw invalidDaemonResponse(response);
  }
  connected?.();
  const reader = response.body.getReader();
  const readFrame = (data: string) => {
    try { return JSON.parse(data); }
    catch (cause) { throw invalidDaemonResponse(response, cause); }
  };
  const decoder = new TextDecoder();
  let cursor = durable?.cursor ?? "0";
  let pending = "";
  try {
    while (true) {
      const chunk = await readDaemonBody(() => reader.read(), signal);
      if (chunk.done) return;
      pending += decoder.decode(chunk.value, { stream: true });
      // Axum terminates each field and frame with LF, including keepalive comments.
      for (let boundary = pending.indexOf("\n\n"); boundary >= 0; boundary = pending.indexOf("\n\n")) {
        const frame = pending.slice(0, boundary);
        pending = pending.slice(boundary + 2);
        if (frame.startsWith(":")) continue;
        const fields = frame.split("\n");
        const id = fields.find(line => line.startsWith("id: "))?.slice(4);
        const event = fields.find(line => line.startsWith("event: "))?.slice(7);
        if (event === "caught_up" && !id) {
          caughtUp?.();
          continue;
        }
        const data = fields.filter(line => line.startsWith("data: ")).map(line => line.slice(6)).join("\n");
        if (event === "device_notification" && !id) {
          notification?.(readFrame(data));
          continue;
        }
        if (event === "credential_request" && !id) {
          credentialRequest?.(readFrame(data));
          continue;
        }
        if (event === "error" && !id) {
          const payload: unknown = readFrame(data);
          const problem = decodeProblem(payload);
          if (problem?.code === "storage_failed") throw new DaemonError(500, problem);
          liveReply?.({ event, data: payload });
          continue;
        }
        if ((event === "fragment" || event === "fragment_snapshot") && !id) {
          liveReply?.({ event, data: readFrame(data) });
          continue;
        }
        if (!durable || !id || !event || !/^\d+$/.test(id) || BigInt(id) <= BigInt(cursor)) continue;
        durable.receive({ id, event, data: readFrame(data) });
        cursor = id;
      }
    }
  } finally {
    void reader.cancel().catch(() => undefined);
  }
}
