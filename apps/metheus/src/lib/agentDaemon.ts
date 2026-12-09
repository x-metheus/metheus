import { Channel } from "@tauri-apps/api/core";
import { maxMessageBytes, prepareAttachment, type DraftAttachment } from "./agentAttachments.ts";
import type { CredentialRequest, CredentialResolution } from "./credentialRequests.ts";
import {
  assertActiveScope, connectionChanged, daemonBootstrap, DaemonError, resultOf, waitFor, withDaemonCancellation, withDaemonRequest,
  type NativeResult,
} from "./daemonIpc.ts";
import { nativeProtocolMismatch, probeDaemonProtocol, protocolMismatch, reportRequestProtocolMismatch } from "./daemonProtocol.ts";
import { commands, type AttachmentResponse, type CancellationId, type ConnectionScope, type DaemonDiagnostics, type JsonResponse, type NotificationDestination, type ProblemBody, type StreamFrame, type StreamRequest } from "./generated/bindings.ts";
import type {
  ActionSelection, ActivityStatus, Bot as AgentBot, CardLink, CardPart as ReplyCard,
  ConversationSnapshot, ConversationTimelinePage, CredentialKind,
  Item as ConversationItem, Message as AgentMessage, ReplyFragment,
  ScheduledRunFailure, SingleSelection, Work as AgentWork,
} from "./generated/daemonApi.ts";
import { decodeDaemonProblem, problemFromError, ProblemError } from "./problems.ts";
import { deviceRevoked, visibleConnectionScope } from "./pairing.ts";

export type {
  ActivityStatus, Bot as AgentBot, BotApproval, CardOutcome, CardPart as ReplyCard, CardResponse, CardState,
  ConversationSnapshot, ConversationTimelinePage, Item as ConversationItem, Message as AgentMessage,
  Question as BotQuestionPrompt, ScheduledRunFailure, ScheduledTaskSettingsShortcut, Work as AgentWork,
} from "./generated/daemonApi.ts";

// Future items still have positions and settlement state for paging and caching.
export type WireTimelineItem = ConversationItem | { kind: string; position: string; settled: boolean };
export type WireTimelinePage = Omit<ConversationTimelinePage, "items"> & { items: WireTimelineItem[] };
export type WireConversationSnapshot = Omit<ConversationSnapshot, "items" | "unsettled"> & WireTimelinePage & {
  unsettled: WireTimelineItem[];
};

export type BotUpdate = Partial<Pick<AgentBot, "name" | "allowAutonomousTaskCreation">>;
export type BotQuestion = Extract<ReplyCard, { kind: "question" }>;
export type BotCardPart = Extract<ReplyCard, { kind: "bot_card" }>;
export type BotCardValue = string | boolean | number | string[];
type ActionSubmission = ActionSelection & { values?: Record<string, BotCardValue> };
export type QuestionAnswer = { questionId: string; optionIds?: string[]; other?: string; text?: string };
export type CardResponseInput = { card: CardLink } & (
  | { selection: SingleSelection; answers?: never; action?: never }
  | { answers: QuestionAnswer[]; selection?: never; action?: never }
  | { action: ActionSubmission; selection?: never; answers?: never }
);
export type CardResponseRequest = CardResponseInput & { requestId: string };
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
export interface ScheduledTasksList {
  plans: ScheduledTask[];
  failures: ScheduledRunFailure[];
}
export interface WebhookSetup { path: string; token: string }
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

export type VaultCredentialKind = CredentialKind;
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
const updatePath = "/update";
const installUpdatePath = "/update/install";

export interface DaemonUpdateStatus {
  version: string;
  state: { kind: "idle" } | { kind: "downloading" | "ready"; version: string } | { kind: "unavailable"; reason: string };
}

async function pairedScope(): Promise<ConnectionScope> {
  const visible = visibleConnectionScope();
  if (visible !== undefined) {
    if (!visible) throw connectionChanged();
    return visible;
  }
  const snapshot = await daemonBootstrap();
  if (!snapshot.paired || !snapshot.baseUrl) throw connectionChanged();
  return { expectedOrigin: snapshot.baseUrl, connectionGeneration: snapshot.connectionGeneration };
}

async function request(path: string, options: JsonRequestOptions = {}, expectedScope?: ConnectionScope) {
  const { signal } = options;
  signal?.throwIfAborted();
  const scope = expectedScope ?? await pairedScope();
  const method = options.method ?? "GET";
  const updateOperation = (method === "GET" && path === updatePath) || (method === "POST" && path === installUpdatePath);
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  if (mismatch && !updateOperation) throw mismatch;
  if (updateOperation) await assertActiveScope(scope);
  const response = await withDaemonCancellation(scope, signal, cancellationId => commands.daemonJsonRequest(scope, {
    method, path, body: options.body ?? null,
  }, cancellationId)).catch(async (cause: unknown) => {
    signal?.throwIfAborted();
    await throwNativeHealthMismatch(cause, scope, signal);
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

export function workNeedsProvider(work?: AgentWork) {
  return work?.reason === "provider_unconfigured" || work?.problem?.code === "provider_unconfigured";
}

async function throwNativeHealthMismatch(cause: unknown, scope: ConnectionScope, signal?: AbortSignal): Promise<void> {
  if (typeof cause !== "object" || !cause || !("code" in cause) || cause.code !== "protocol_version_mismatch") return;
  const appVersion = await assertActiveScope(scope);
  signal?.throwIfAborted();
  const mismatch = nativeProtocolMismatch(cause, scope.expectedOrigin, true, appVersion, scope.connectionGeneration);
  if (mismatch) throw mismatch;
}

async function checkedResponse<T extends JsonResponse | AttachmentResponse<unknown>>(scope: ConnectionScope, response: T, signal?: AbortSignal): Promise<T> {
  if (response.connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
  const protocolVersion = await assertActiveScope(scope);
  signal?.throwIfAborted();
  const { outcome, status } = response;
  if (outcome.kind === "problem") {
    if (outcome.problem.code === "provider_unconfigured") reportProviderUnconfigured(scope);
    if (status === 401 && outcome.problem.code === "device_pairing_required") deviceRevoked(scope);
    throw new DaemonError(status, outcome.problem);
  }
  if (outcome.kind === "unknown_daemon_problem") {
    throw new DaemonError(status, {
      code: "desktop_unknown_daemon_problem", daemonCode: outcome.code, message: outcome.message,
    });
  }
  if (outcome.kind === "protocol_mismatch") {
    if (status === 409) throw reportRequestProtocolMismatch(scope.expectedOrigin, outcome.protocolVersion, protocolVersion, scope.connectionGeneration);
    throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  }
  return response;
}

async function json<T>(path: string, options?: JsonRequestOptions, scope?: ConnectionScope): Promise<T> {
  const { status, outcome } = await request(path, options, scope);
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
  const response = await withDaemonCancellation(scope, signal, cancellationId => run(scope, cancellationId)).catch(async (cause: unknown) => {
    await throwNativeHealthMismatch(cause, scope, signal);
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
  async updateStatus(scope: ConnectionScope, signal: AbortSignal): Promise<DaemonUpdateStatus> {
    const status = await json<DaemonUpdateStatus>(updatePath, { signal }, scope);
    if (typeof status?.version !== "string" || !status.version || typeof status.state?.kind !== "string" ||
      (status.state.kind === "ready" && (typeof status.state.version !== "string" || !status.state.version))) {
      throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" });
    }
    return status;
  },
  async installUpdate(scope: ConnectionScope, version: string, signal: AbortSignal): Promise<void> {
    const response = await request(installUpdatePath, { method: "POST", body: JSON.stringify({ version }), signal }, scope);
    if (response.status !== 202) throw new DaemonError(response.status, { code: "shell_daemon_response_invalid" });
  },
  async diagnostics(signal: AbortSignal, scope: ConnectionScope): Promise<DaemonDiagnostics> {
    const diagnostics = await json<DaemonDiagnostics>("/diagnostics", { signal }, scope);
    if (typeof diagnostics?.buildVersion !== "string" || diagnostics.buildVersion.trim() === "") {
      throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" });
    }
    return diagnostics;
  },
  bots: (signal?: AbortSignal, scope?: ConnectionScope) => json<AgentBot[]>("/bots", signal ? { signal } : {}, scope),
  create: (name: string, scope?: ConnectionScope) => json<AgentBot>("/bots", { method: "POST", body: JSON.stringify({ name }) }, scope),
  async conversation(id: string, signal?: AbortSignal, expectedScope?: ConnectionScope) {
    const scope = expectedScope ?? await pairedScope();
    const snapshot = await json<WireConversationSnapshot>(botPath(id), signal ? { signal } : {}, scope);
    if (snapshot.work?.some(workNeedsProvider)) reportProviderUnconfigured(scope);
    return snapshot;
  },
  timelinePage: (id: string, before: string, limit: number, signal: AbortSignal, scope?: ConnectionScope) =>
    json<WireTimelinePage>(`${botPath(id)}/timeline?${new URLSearchParams({ before, limit: String(limit) })}`, { signal }, scope),
  updateBot: (id: string, update: BotUpdate, scope?: ConnectionScope) =>
    json<AgentBot>(botPath(id), { method: "PATCH", body: JSON.stringify(update) }, scope),
  async remove(id: string, scope?: ConnectionScope) { await request(botPath(id), { method: "DELETE" }, scope); },
  async send(id: string, text: string, selected: readonly DraftAttachment[], expectedScope?: ConnectionScope) {
    const scope = expectedScope ?? await pairedScope();
    const requestId = crypto.randomUUID();
    const attachments = selected.length ? await Promise.all(selected.map(prepareAttachment)) : undefined;
    await assertActiveScope(scope);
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
        await waitFor(delay);
        await assertActiveScope(scope).catch(() => { throw new MessageSendUnconfirmed(error); });
      }
    }
  },
  respondToCard: (id: string, response: CardResponseRequest, scope?: ConnectionScope) =>
    json<AgentMessage>(`${botPath(id)}/card-responses`, { method: "POST", body: JSON.stringify(response) }, scope),
  scheduledTasks: (id: string, signal: AbortSignal, scope?: ConnectionScope) =>
    json<ScheduledTasksList>(`${botPath(id)}/scheduled-tasks`, { signal }, scope),
  async dismissScheduledRunFailure(botId: string, runId: string, scope: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/failures/${encodeURIComponent(runId)}`, { method: "DELETE" }, scope);
  },
  webhookSetup: (botId: string, taskId: string, scope: ConnectionScope) =>
    json<WebhookSetup>(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}/webhook`, {}, scope),
  async deleteScheduledTask(botId: string, taskId: string, scope?: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, { method: "DELETE" }, scope);
  },
  async toggleScheduledTask(botId: string, taskId: string, enabled: boolean, scope?: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, {
      method: "PATCH", body: JSON.stringify({ enabled }),
    }, scope);
  },
  attachment: (botId: string, id: string, signal: AbortSignal, expectedScope?: ConnectionScope) =>
    requestAttachment(signal, (scope, cancellationId) => commands.previewDaemonAttachment(scope, attachmentPath(botId, id), cancellationId), expectedScope),
  saveAttachment: (botId: string, id: string, filename: string, signal?: AbortSignal, expectedScope?: ConnectionScope) =>
    requestAttachment(signal, (scope, cancellationId) => commands.downloadDaemonAttachment(scope, {
      path: attachmentPath(botId, id), filename,
    }, cancellationId), expectedScope),
  async retry(id: string, messageId: number, scope?: ConnectionScope) { await request(`${botPath(id)}/work/${messageId}/retry`, { method: "POST" }, scope); },
  botPermissions: (signal: AbortSignal, scope?: ConnectionScope) =>
    json<BotPermissionSettings>("/settings/bot-permissions", { signal }, scope),
  saveBotPermissions: (permissions: BotPermissionSettings, scope?: ConnectionScope) =>
    json<BotPermissionSettings>("/settings/bot-permissions", {
      method: "PUT", body: JSON.stringify(permissions),
    }, scope),
  vaultCredentials: (signal: AbortSignal, scope: ConnectionScope) => json<VaultCredential[]>(vaultPath, { signal }, scope),
  saveVaultCredential: (update: VaultCredentialUpdate, handle: string | undefined, scope: ConnectionScope) =>
    json<VaultCredential>(handle ? vaultCredentialPath(handle) : vaultPath, {
      method: handle ? "PATCH" : "POST", body: JSON.stringify(update),
    }, scope),
  async pendingCredentialRequests(signal: AbortSignal, scope: ConnectionScope): Promise<CredentialRequest[]> {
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
  validateCredentialBindings: (allowedHosts: string[], signal: AbortSignal, scope: ConnectionScope) =>
    json<string[]>("/credential-requests/host-bindings", { method: "POST", body: JSON.stringify(allowedHosts), signal }, scope),
  async resolveCredentialRequest({ bot, id }: Pick<CredentialRequest, "bot" | "id">, resolution: CredentialResolution, scope: ConnectionScope) {
    await request(`${botPath(bot)}/credential-requests/${encodeURIComponent(id)}`, {
      method: "POST", body: JSON.stringify(resolution),
    }, scope);
  },
  async removeVaultCredential(handle: string, scope: ConnectionScope) {
    await request(vaultCredentialPath(handle), { method: "DELETE" }, scope);
  },
  mcpApps: (signal: AbortSignal, scope: ConnectionScope) => json<McpApp[]>(mcpAppsPath, { signal }, scope),
  mcpApp: (id: string, signal: AbortSignal, scope: ConnectionScope) => json<McpApp>(mcpAppPath(id), { signal }, scope),
  createMcpApp: (app: McpAppUpdate, scope: ConnectionScope) =>
    json<McpApp>(mcpAppsPath, { method: "POST", body: JSON.stringify(app) }, scope),
  saveMcpApp: (id: string, app: McpAppUpdate, scope: ConnectionScope) =>
    json<McpApp>(mcpAppPath(id), { method: "PUT", body: JSON.stringify(app) }, scope),
  saveMcpPermissions: (id: string, permission: McpPermission, scope: ConnectionScope) =>
    json<McpApp>(mcpAppPath(id), { method: "PATCH", body: JSON.stringify({ permission }) }, scope),
  startMcpAuthorization: (app: string, connection: string | undefined, redirectUri: string | undefined, signal: AbortSignal, scope: ConnectionScope) =>
    json<{ id: string; authorizationUrl: string }>(`${mcpAppPath(app)}/authorization`, {
      method: "POST", body: JSON.stringify({ connection, redirectUri }), signal,
    }, scope),
  mcpAuthorization: (id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<McpAuthorization>(mcpAuthorizationPath(id), { signal }, scope),
  async submitMcpAuthorizationCallback(id: string, query: string, signal: AbortSignal, scope: ConnectionScope) {
    await request(`${mcpAuthorizationPath(id)}/callback`, { method: "POST", body: JSON.stringify({ query }), signal }, scope);
  },
  async cancelMcpAuthorization(id: string, scope: ConnectionScope) {
    await request(mcpAuthorizationPath(id), { method: "DELETE" }, scope);
  },
  async removeMcpApp(id: string, scope: ConnectionScope) {
    await request(mcpAppPath(id), { method: "DELETE" }, scope);
  },
  async removeMcpConnection(app: string, connection: string, scope: ConnectionScope) {
    await request(mcpConnectionPath(app, connection), { method: "DELETE" }, scope);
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
type DiscardedFragmentFrame = { id?: never; event: "fragment_discarded"; data: Omit<ReplyFragment, "text"> };
type ActivityStatusFrame = { id?: never; event: "activity_status"; data: (Omit<ActivityStatus, "text"> & { text: string | null }) | null };
type NativeDesktopConsentFrame = { id?: never; event: "native_desktop_consent"; data: boolean };
type TransientTurnErrorFrame = { id?: never; event: "error"; data: unknown };
export type ConversationFrame = DurableConversationFrame | ReplyFragmentFrame | DiscardedFragmentFrame
  | ActivityStatusFrame | NativeDesktopConsentFrame | TransientTurnErrorFrame;
export type DeviceNotification = { sequence: string; bot: string; botName: string } & (
  | { kind: "credential_request_required"; destination: "conversation"; requestId: string }
  | { kind: "actionable_failure"; destination: NotificationDestination }
  | { kind: "background_result"; destination: "conversation"; summary?: string }
  | { kind: "approval_required" | "desktop_approval_required"; destination: "conversation" }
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
      } else if (event === "error" && decodeDaemonProblem(payload)?.code === "provider_unconfigured") {
        reportProviderUnconfigured(scope);
      }
      received({ id, event, data: payload });
      cursor = id;
    } else if (event === "fragment" || event === "fragment_snapshot") {
      received({ event, data: readEventData<ReplyFragment>(data) });
    } else if (event === "fragment_discarded") {
      received({ event, data: readEventData<DiscardedFragmentFrame["data"]>(data) });
    } else if (event === "activity_status") {
      received({ event, data: readEventData<ActivityStatusFrame["data"]>(data) });
    } else if (event === "native_desktop_consent") {
      received({ event, data: readEventData<NativeDesktopConsentFrame["data"]>(data) });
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
  scope: ConnectionScope,
  signal: AbortSignal,
  received: (frame: ConversationSyncFrame) => void,
): Promise<void> {
  await probeDaemonProtocol(scope.expectedOrigin, { signal, pairedScope: scope });
  await followDaemonEvents(scope, { path: "/conversations/events", lastEventId: null }, signal, payload => {
    if (payload.kind !== "event" || payload.id) return;
    const { event, data } = payload;
    if (event === "caught_up") received({ event });
    else if (event === "device_notification") received({ event, data: readEventData<DeviceNotification>(data) });
    else if (event === "credential_request") received({ event, data: readEventData<CredentialRequest>(data) });
    else if (event === "error") {
      const problem = decodeDaemonProblem(readStreamError(data, scope));
      if (problem?.code === "desktop_unknown_daemon_problem") throw new DaemonError(undefined, problem);
    }
  });
}

function readEventData<T>(data: string): T {
  try { return JSON.parse(data); }
  catch (cause) { throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" }, { cause }); }
}

function readStreamError(data: string, scope: ConnectionScope): unknown {
  const payload = readEventData<unknown>(data);
  const problem = decodeDaemonProblem(payload);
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
        await assertActiveScope(scope);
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
    await throwNativeHealthMismatch(cause, scope, streamSignal);
    if (cause instanceof DaemonError) throw cause;
    throw new DaemonError(undefined, problemFromError(cause), { cause });
  } finally {
    if (channel) channel.onmessage = () => {};
  }
  await checkedResponse(scope, response, signal);
}
