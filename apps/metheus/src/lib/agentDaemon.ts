import { Channel } from "@tauri-apps/api/core";
import { maxMessageBytes, prepareAttachment, type AgentAttachment, type DraftAttachment } from "./agentAttachments.ts";
import type { CredentialRequest, CredentialResolution } from "./credentialRequests.ts";
import { connectionChanged, daemonBootstrap, DaemonError, resultOf, withDaemonCancellation, withDaemonRequest, type NativeResult } from "./daemonIpc.ts";
import { probeDaemonProtocol, protocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { commands, type AttachmentResponse, type CancellationId, type ConnectionScope, type JsonResponse, type StreamFrame, type StreamRequest } from "./generated/bindings.ts";
import type { ProblemBody } from "./generated/problems.ts";
import { decodeProblem, problemFromError, ProblemError } from "./problems.ts";
import { deviceRevoked, visibleConnectionScope } from "./pairing.ts";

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

export { DaemonError } from "./daemonIpc.ts";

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

type JsonRequestOptions = Pick<RequestInit, "method"> & { body?: string; signal?: AbortSignal };

async function pairedScope(expectedOrigin?: string): Promise<ConnectionScope> {
  const visible = visibleConnectionScope();
  if (visible !== undefined) {
    if (!visible || (expectedOrigin !== undefined && visible.expectedOrigin !== expectedOrigin)) throw connectionChanged();
    return visible;
  }
  const snapshot = await daemonBootstrap();
  if (!snapshot.paired || !snapshot.baseUrl || (expectedOrigin !== undefined && snapshot.baseUrl !== expectedOrigin)) {
    throw connectionChanged();
  }
  return { expectedOrigin: snapshot.baseUrl, connectionGeneration: snapshot.connectionGeneration };
}

async function checkActiveScope(scope: ConnectionScope) {
  const current = await daemonBootstrap();
  const visible = visibleConnectionScope();
  if (!current.paired || current.baseUrl !== scope.expectedOrigin || current.connectionGeneration !== scope.connectionGeneration ||
    (visible !== undefined && (!visible || visible.expectedOrigin !== scope.expectedOrigin || visible.connectionGeneration !== scope.connectionGeneration))) {
    throw connectionChanged();
  }
  return current;
}

async function request(path: string, options: JsonRequestOptions = {}, daemon?: string | ConnectionScope) {
  const { signal } = options;
  signal?.throwIfAborted();
  const scope = typeof daemon === "object" ? daemon : await pairedScope(daemon);
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  if (mismatch) throw mismatch;
  const response = await withDaemonCancellation(scope, signal, cancellationId => commands.daemonJsonRequest(scope, {
    method: options.method ?? "GET", path, body: options.body ?? null,
  }, cancellationId)).catch((cause: unknown) => {
    signal?.throwIfAborted();
    if (cause instanceof DaemonError) throw cause;
    throw new DaemonError(undefined, problemFromError(cause), { cause });
  });
  return checkedResponse(scope, response, signal);
}

const providerListeners = new Set<(scope: ConnectionScope) => void>();

export function subscribeProviderUnconfigured(listener: (scope: ConnectionScope) => void) {
  providerListeners.add(listener);
  return () => { providerListeners.delete(listener); };
}

function reportProviderUnconfigured(scope: ConnectionScope) {
  for (const listener of providerListeners) listener(scope);
}

function workNeedsProvider(work?: AgentWork) {
  return work?.reason === "provider_unconfigured" || work?.problem?.code === "provider_unconfigured";
}

async function checkedResponse<T extends JsonResponse | AttachmentResponse<unknown>>(scope: ConnectionScope, response: T, signal?: AbortSignal): Promise<T> {
  if (response.connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
  const { protocol } = await checkActiveScope(scope);
  signal?.throwIfAborted();
  const { outcome, status } = response;
  if (outcome.kind === "problem") {
    if (outcome.problem.code === "provider_unconfigured") reportProviderUnconfigured(scope);
    if (status === 401 && outcome.problem.code === "device_pairing_required") deviceRevoked(scope);
    throw new DaemonError(status, outcome.problem);
  }
  if (outcome.kind === "protocol_mismatch") {
    if (status === 409) throw reportProtocolMismatch(scope.expectedOrigin, outcome.protocolVersion, protocol.version, scope.connectionGeneration);
    throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  }
  return response;
}

async function json<T>(path: string, options?: JsonRequestOptions, daemon?: string | ConnectionScope): Promise<T> {
  const { status, outcome } = await request(path, options, daemon);
  if (outcome.kind === "json") return outcome.body as T;
  throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
}

async function requestAttachment<T>(
  signal: AbortSignal | undefined,
  run: (scope: ConnectionScope, cancellationId: CancellationId | null) => Promise<NativeResult<AttachmentResponse<T>>>,
  expectedScope?: ConnectionScope,
): Promise<T> {
  signal?.throwIfAborted();
  const scope = expectedScope ?? await pairedScope();
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  if (mismatch) throw mismatch;
  const response = await withDaemonCancellation(scope, signal, cancellationId => run(scope, cancellationId)).catch((cause: unknown) => {
    signal?.throwIfAborted();
    const problem = problemFromError(cause);
    if (problem.code === "shell_connection_changed") throw connectionChanged();
    throw cause;
  });
  const { status, outcome } = await checkedResponse(scope, response, signal);
  if (outcome.kind === "success") return outcome.value;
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
  bots: (signal?: AbortSignal, scope?: ConnectionScope) => json<AgentBot[]>("/bots", signal ? { signal } : {}, scope),
  create: (name: string, scope?: ConnectionScope) => json<AgentBot>("/bots", { method: "POST", body: JSON.stringify({ name }) }, scope),
  async conversation(id: string, signal?: AbortSignal, expectedScope?: ConnectionScope) {
    const scope = expectedScope ?? await pairedScope();
    const snapshot = await json<ConversationSnapshot>(botPath(id), signal ? { signal } : {}, scope);
    if (snapshot.work?.some(workNeedsProvider)) reportProviderUnconfigured(scope);
    return snapshot;
  },
  timelinePage: (id: string, before: string, limit: number, signal: AbortSignal, scope?: ConnectionScope) =>
    json<ConversationTimelinePage>(`${botPath(id)}/timeline?${new URLSearchParams({ before, limit: String(limit) })}`, { signal }, scope),
  updateBot: (id: string, update: BotUpdate, scope?: ConnectionScope) =>
    json<AgentBot>(botPath(id), { method: "PATCH", body: JSON.stringify(update) }, scope),
  async remove(id: string, scope?: ConnectionScope) { await request(botPath(id), { method: "DELETE" }, scope); },
  async send(id: string, text: string, selected: readonly DraftAttachment[], expectedScope?: ConnectionScope) {
    const scope = expectedScope ?? await pairedScope();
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
  respondToCard: (id: string, response: CardResponseRequest, scope?: ConnectionScope) =>
    json<AgentMessage>(`${botPath(id)}/card-responses`, { method: "POST", body: JSON.stringify(response) }, scope),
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
  attachment: (botId: string, id: string, signal: AbortSignal, expectedScope?: ConnectionScope) =>
    requestAttachment(signal, (scope, cancellationId) => commands.previewDaemonAttachment(scope, attachmentPath(botId, id), cancellationId), expectedScope),
  saveAttachment: (botId: string, id: string, filename: string, signal?: AbortSignal, expectedScope?: ConnectionScope) =>
    requestAttachment(signal, (scope, cancellationId) => commands.downloadDaemonAttachment(scope, {
      path: attachmentPath(botId, id), filename,
    }, cancellationId), expectedScope),
  async retry(id: string, messageId: number, scope?: ConnectionScope) { await request(`${botPath(id)}/work/${messageId}/retry`, { method: "POST" }, scope); },
  async retryTool(id: string, call: string, scope?: ConnectionScope) {
    await request(`${botPath(id)}/tools/${encodeURIComponent(call)}/retry`, { method: "POST" }, scope);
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
  async pendingCredentialRequests(daemon: string | ConnectionScope, signal: AbortSignal): Promise<CredentialRequest[]> {
    const scope = typeof daemon === "object" ? daemon : await pairedScope(daemon);
    const bots = await json<AgentBot[]>("/bots", { signal }, scope);
    const requests = await Promise.all(bots.map(async ({ id }) => {
      try {
        return await json<CredentialRequest[]>(`${botPath(id)}/credential-requests?status=pending`, { signal }, scope);
      } catch (error) {
        if (error instanceof DaemonError && error.status === 404) return [];
        throw error;
      }
    }));
    return requests.flat();
  },
  pendingCredentialRecoveries: (daemon: string | ConnectionScope, signal: AbortSignal) =>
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
  startMcpAuthorization: (scope: ConnectionScope, app: string, connection: string | undefined, redirectUri: string | undefined, signal: AbortSignal) =>
    json<{ id: string; authorizationUrl: string }>(`${mcpAppPath(app)}/authorization`, {
      method: "POST", body: JSON.stringify({ connection, redirectUri }), signal,
    }, scope),
  mcpAuthorization: (scope: ConnectionScope, id: string, signal: AbortSignal) =>
    json<McpAuthorization>(mcpAuthorizationPath(id), { signal }, scope),
  async submitMcpAuthorizationCallback(scope: ConnectionScope, id: string, query: string, signal: AbortSignal) {
    await request(`${mcpAuthorizationPath(id)}/callback`, { method: "POST", body: JSON.stringify({ query }), signal }, scope);
  },
  async cancelMcpAuthorization(scope: ConnectionScope, id: string) {
    await request(mcpAuthorizationPath(id), { method: "DELETE" }, scope);
  },
  async removeMcpApp(daemon: string, id: string) {
    await request(mcpAppPath(id), { method: "DELETE" }, daemon);
  },
  async removeMcpConnection(daemon: string, app: string, connection: string) {
    await request(mcpConnectionPath(app, connection), { method: "DELETE" }, daemon);
  },
  async respondApproval(id: string, approval: string, decision: ApprovalDecision, scope?: ConnectionScope) {
    await request(`${botPath(id)}/approvals/${encodeURIComponent(approval)}`, {
      method: "POST", body: JSON.stringify({ decision }),
    }, scope);
  },
  settings: (signal?: AbortSignal, scope?: ConnectionScope) => json<AgentSettings>("/settings", signal ? { signal } : {}, scope),
  saveSettings: (settings: { provider: Provider; model: string; apiKey?: string }, confirmed = false, scope?: ConnectionScope) =>
    json<AgentSettings>(switchPath("/settings", confirmed), { method: "PUT", body: JSON.stringify(settings) }, scope),
  providerConfigurations: (signal: AbortSignal, scope?: ConnectionScope) => json<ProviderConfigurations>(providersPath, { signal }, scope),
  providerModels: (connection: ProviderConnection & { id?: string }, signal: AbortSignal, scope?: ConnectionScope) =>
    json<{ models: string[] }>(`${providersPath}/models`, { method: "POST", body: JSON.stringify(connection), signal }, scope),
  saveProviderConfiguration: (configuration: ProviderConfigurationUpdate, edit?: Pick<ProviderConfiguration, "id" | "revision">, confirmed = false, scope?: ConnectionScope) =>
    json<ProviderConfigurations>(switchPath(edit ? providerPath(edit.id) : providersPath, confirmed), {
      method: edit ? "PUT" : "POST",
      body: JSON.stringify(edit ? { ...configuration, revision: edit.revision } : configuration),
    }, scope),
  activateProviderConfiguration: (id: string, confirmed = false, scope?: ConnectionScope) =>
    json<ProviderConfigurations>(switchPath(`${providerPath(id)}/activate`, confirmed), { method: "POST" }, scope),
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
  expectedScope?: ConnectionScope,
): Promise<void> {
  const scope = expectedScope ?? await pairedScope();
  await followDaemonEvents(scope, { path: `${botPath(botId)}/events`, lastEventId: cursor }, signal, payload => {
    if (payload.kind === "connected") {
      connected();
      return;
    }
    const { id, event, data } = payload;
    if (id) {
      if (!/^\d+$/.test(id) || BigInt(id) <= BigInt(cursor)) return;
      const payload = readEventData<unknown>(data);
      if (event === "item") {
        const item = payload as ConversationItem;
        if (item?.kind === "message" && workNeedsProvider(item.work)) reportProviderUnconfigured(scope);
      } else if (event === "error" && decodeProblem(payload)?.code === "provider_unconfigured") {
        reportProviderUnconfigured(scope);
      }
      received({ id, event, data: payload });
      cursor = id;
    } else if (event === "fragment" || event === "fragment_snapshot") {
      received({ event, data: readEventData<ReplyFragment>(data) });
    } else if (event === "error") {
      received({ event, data: readStreamError(data, scope) });
    }
  });
}

export async function probePairedDaemonProtocol(signal: AbortSignal, expectedScope?: ConnectionScope): Promise<true> {
  const scope = expectedScope ?? await pairedScope();
  return probeDaemonProtocol(scope.expectedOrigin, { signal, pairedScope: scope });
}

export async function followConversationSync(
  daemon: string | ConnectionScope,
  signal: AbortSignal,
  received: (frame: ConversationSyncFrame) => void,
): Promise<void> {
  const scope = typeof daemon === "object" ? daemon : await pairedScope(daemon);
  await probeDaemonProtocol(scope.expectedOrigin, { signal, pairedScope: scope });
  await followDaemonEvents(scope, { path: "/conversations/events", lastEventId: null }, signal, payload => {
    if (payload.kind !== "event" || payload.id) return;
    const { event, data } = payload;
    if (event === "caught_up") received({ event });
    else if (event === "device_notification") received({ event, data: readEventData<DeviceNotification>(data) });
    else if (event === "credential_request") received({ event, data: readEventData<CredentialRequest>(data) });
    else if (event === "error") readStreamError(data, scope);
  });
}

function readEventData<T>(data: string): T {
  try { return JSON.parse(data); }
  catch (cause) { throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" }, { cause }); }
}

function readStreamError(data: string, scope: ConnectionScope): unknown {
  const payload = readEventData<unknown>(data);
  const problem = decodeProblem(payload);
  if (problem?.code === "provider_unconfigured") reportProviderUnconfigured(scope);
  if (problem?.code === "storage_failed") throw new DaemonError(500, problem);
  return payload;
}

async function followDaemonEvents(
  scope: ConnectionScope,
  request: StreamRequest,
  signal: AbortSignal,
  received: (payload: StreamFrame["payload"]) => void,
): Promise<void> {
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  if (mismatch) throw mismatch;
  const stop = new AbortController();
  const streamSignal = AbortSignal.any([signal, stop.signal]);
  let channel: Channel<StreamFrame> | undefined;
  let response: JsonResponse;
  try {
    response = await withDaemonRequest(scope, streamSignal, handle => {
      const frames = channel = new Channel<StreamFrame>();
      async function receive(frame: StreamFrame) {
        if (frame.connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
        await checkActiveScope(scope);
        streamSignal.throwIfAborted();
        received(frame.payload);
        streamSignal.throwIfAborted();
        await resultOf(commands.acknowledgeDaemonStream(handle, frame.sequence));
      }
      frames.onmessage = frame => {
        if (!streamSignal.aborted) void receive(frame).catch(cause => stop.abort(cause));
      };
      return commands.streamDaemonEvents(handle, request, frames);
    });
  } catch (cause) {
    signal.throwIfAborted();
    if (cause instanceof DaemonError) throw cause;
    const problem = problemFromError(cause);
    if (problem.code === "shell_connection_changed") throw connectionChanged();
    throw new DaemonError(undefined, problem, { cause });
  } finally {
    if (channel) channel.onmessage = () => {};
  }
  await checkedResponse(scope, response, signal);
}
