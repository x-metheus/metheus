import type { ActionMessage } from "@a2ui/web_core/v1_0";
import { Channel } from "@tauri-apps/api/core";
import { validateAttachment, type ChatUpload, type DraftAttachment, type MessageSubmission } from "./agentAttachments.ts";
import type { CredentialRequest, CredentialResolution } from "./credentialRequests.ts";
import {
  assertActiveScope, connectionChanged, DaemonError, resultOf, waitFor, withDaemonCancellation, withDaemonRequest,
  type NativeResult,
} from "./daemonIpc.ts";
import { daemonHealthProtocol, daemonSupportsProtocol, nativeProtocolMismatch, probeDaemonProtocol, protocolMismatch, reportRequestProtocolMismatch } from "./daemonProtocol.ts";
import type { ScreenChannel } from "./screenChannel.ts";
import { commands, type ScreenGrant, type AttachmentResponse, type CancellationHandle, type CancellationId, type ConnectionScope, type DaemonDiagnostics, type JsonResponse, type StreamFrame, type StreamRequest, type UploadChunkRequest, type UploadReceipt, type UploadTarget } from "./generated/bindings.ts";
import type {
  ActivityStatusUpdate, AgentSettings, Bot as AgentBot, BotCapabilities, BotScreenPreview, BotPermissionSettings, CardLink, CardPart as ReplyCard, Receipt as CardReceipt,
  ChatWait, CollaborationDecision, ConversationPreview, ConversationSnapshot, ConversationTimelinePage, CredentialKind as VaultCredentialKind, DaemonUpdateStatus, MessageSearchPage, SourceLink,
  DeviceNotification, Item as ConversationItem, LibraryChanged, LibraryFilter, LibraryLocator, LibraryMetadata, LibraryPage, McpApp, McpAuthorization, McpAuthorizationStart, McpPermission,
  Message as AgentMessage, PendingDeletion, ProviderAuthentication, ProviderConfiguration, ProviderConfigurations, ProviderModels,
  ScheduledTasksList, ScreenCommand, ScreenControl, SingleSelection, Space, TranscriptionPlan, TranscriptionRequest, TranscriptionStatus,
  VaultCredential, WebhookSetup, Work as AgentWork,
} from "./generated/daemonApi.ts";
import { decodeDaemonProblem, problemFromError, ProblemError } from "./problems.ts";
import { deviceRevoked } from "./pairing.ts";

export type {
  ActivityStatus, ActivityStatusUpdate, AgentSettings, Bot as AgentBot, BotApproval, BotPermissionSettings, CardOutcome,
  CardPart as ReplyCard, CardResponse, CardState, Receipt as CardReceipt, ChatWait, ConversationSnapshot, ConversationTimelinePage,
  Collaboration, CollaborationAction, CredentialKind as VaultCredentialKind, DaemonUpdateStatus, DeviceNotification, Item as ConversationItem,
  McpApp, McpConnection, McpPermission, Message as AgentMessage, ProviderAuthentication,
  ProviderConfiguration, ProviderConfigurations, Question as BotQuestionPrompt, Recurrence as ScheduleRecurrence,
  ScheduledRunFailure, ScheduledTask, ScheduledTasksList, ScreenCommand, ScreenControl, Space, VaultCredential, VaultField, WebhookSetup, Work as AgentWork,
} from "./generated/daemonApi.ts";

// Future items still have positions and settlement state for paging and caching.
export type WireTimelineItem = ConversationItem | { kind: string; position: string; settled: boolean };
export type WireTimelinePage = Omit<ConversationTimelinePage, "items"> & { items: WireTimelineItem[] };
export type WireConversationSnapshot = Omit<ConversationSnapshot, "items" | "unsettled"> & WireTimelinePage & {
  unsettled: WireTimelineItem[];
};

export type BotUpdate = Partial<Pick<AgentBot, "name" | "avatar" | "allowAutonomousTaskCreation">> & {
  pin?: { kind: "pin"; before?: string } | { kind: "unpin" };
  space?: { kind: "home"; before?: string } | { kind: "space"; id: string; before?: string };
};
export type BotQuestion = Extract<ReplyCard, { kind: "question" }>;
export type BotCardPart = Extract<ReplyCard, { kind: "bot_card" }>;
export type BotCardValue = string | boolean | number | string[];
type ActionSubmission = ActionMessage & {
  action: { metadata: { extensions: { metheus: {
    revision: number;
    itemKey?: string;
    values?: Record<string, BotCardValue>;
  } } } };
};
export type QuestionAnswer = { questionId: string; optionIds?: string[]; other?: string; text?: string };
export type CardResponseInput = { card: CardLink } & (
  | { selection: SingleSelection; answers?: never; action?: never }
  | { answers: QuestionAnswer[]; selection?: never; action?: never }
  | { action: ActionSubmission; selection?: never; answers?: never }
);
export type CardResponseRequest = CardResponseInput & { requestId: string };

export function itemWork(item: Extract<ConversationItem, { kind: "message" }>): AgentWork[] {
  const work = item.work ? [item.work] : [];
  for (const state of item.cardStates ?? []) if (state.work) work.push(state.work);
  return work;
}

export type McpAppUpdate = Pick<McpApp, "name" | "description" | "endpoint" | "account" | "permission"> & {
  authentication: Exclude<McpApp["authentication"], "oauth">;
  credential?: string;
};
export type ApprovalDecision = "approve" | "deny";
export type Provider = "openai" | "anthropic";

export interface ProviderConnection {
  baseUrl: string;
  authentication: ProviderAuthentication;
  apiKey?: string;
}

type ProviderConfigurationUpdate = ProviderConnection & Pick<ProviderConfiguration, "name" | "model">;

export type VaultCredentialUpdate = Pick<VaultCredential,
  "name" | "description" | "allowedHosts" | "requireApprovalOnUse" | "allowInQuery"
> & {
  kind?: VaultCredentialKind;
  revision?: number;
  fields: { name: string; label?: string; value: string | null }[];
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

type DaemonCall<T> = {
  request: (cancellationId: CancellationId | null) => Promise<NativeResult<T>>;
  allowProtocolMismatch?: boolean;
} | {
  stream: (handle: CancellationHandle) => Promise<NativeResult<T>>;
  streamSignal: AbortSignal;
};

async function daemonCall<T extends JsonResponse | AttachmentResponse<unknown>>(
  scope: ConnectionScope,
  signal: AbortSignal | undefined,
  run: DaemonCall<T>,
): Promise<T> {
  signal?.throwIfAborted();
  const allowProtocolMismatch = "request" in run && run.allowProtocolMismatch;
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  if (mismatch && !allowProtocolMismatch) throw mismatch;
  if (allowProtocolMismatch) await assertActiveScope(scope);
  let response: T;
  try {
    response = "stream" in run
      ? await withDaemonRequest(scope, run.streamSignal, run.stream)
      : await withDaemonCancellation(scope, signal, run.request);
  } catch (cause) {
    signal?.throwIfAborted();
    await throwNativeHealthMismatch(cause, scope, "stream" in run ? run.streamSignal : signal);
    if (cause instanceof DaemonError) throw cause;
    throw new DaemonError(undefined, problemFromError(cause), { cause });
  }
  return checkedResponse(scope, response, signal);
}

function request(path: string, options: JsonRequestOptions, scope: ConnectionScope) {
  const method = options.method ?? "GET";
  const allowProtocolMismatch = (method === "GET" && path === updatePath) || (method === "POST" && path === installUpdatePath);
  return daemonCall(scope, options.signal, {
    allowProtocolMismatch,
    request: cancellationId => commands.daemonJsonRequest(scope, { method, path, body: options.body ?? null }, cancellationId),
  });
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

async function json<T>(path: string, options: JsonRequestOptions, scope: ConnectionScope): Promise<T> {
  const { status, outcome } = await request(path, options, scope);
  if (outcome.kind === "json") return outcome.body as T;
  throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
}

async function requestAttachment<T>(
  scope: ConnectionScope,
  signal: AbortSignal | undefined,
  run: (cancellationId: CancellationId | null) => Promise<NativeResult<AttachmentResponse<T>>>,
): Promise<T> {
  const { status, outcome } = await daemonCall(scope, signal, { request: run });
  if (outcome.kind === "success") return outcome.value;
  throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
}

async function uploadAttachment(
  botId: string, file: File, target: UploadTarget, idempotencyKey: string, signal: AbortSignal, scope: ConnectionScope,
): Promise<UploadReceipt> {
  const stop = new AbortController();
  const streamSignal = AbortSignal.any([signal, stop.signal]);
  const { status, outcome } = await daemonCall<AttachmentResponse<UploadReceipt>>(scope, signal, {
    streamSignal,
    stream: async handle => {
      const chunks = new Channel<UploadChunkRequest>();
      chunks.onmessage = async ({ connectionGeneration, offset, length }) => {
        try {
          if (connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
          await assertActiveScope(scope);
          streamSignal.throwIfAborted();
          let bytes: ArrayBuffer;
          try {
            bytes = await file.slice(offset, offset + length).arrayBuffer();
          } catch (cause) {
            throw new ProblemError({ code: "desktop_attachment_unreadable", params: { name: file.name } }, undefined, { cause });
          }
          streamSignal.throwIfAborted();
          await resultOf(commands.writeDaemonUploadChunk(handle, offset, Array.from(new Uint8Array(bytes))));
        } catch (cause) {
          stop.abort(cause);
        }
      };
      try {
        return await commands.uploadDaemonAttachment(handle, {
          botId, target, idempotencyKey, filename: file.name, byteSize: file.size,
        }, chunks);
      } finally {
        chunks.onmessage = () => {};
      }
    },
  });
  if (outcome.kind === "success") return outcome.value;
  throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
}

const spacePath = (id: string) => `/spaces/${encodeURIComponent(id)}`;
export type LibrarySearch = { filter: LibraryFilter; query: string };

const botPath = (id: string) => `/bots/${encodeURIComponent(id)}`;
const collaborationPath = (bot: string, id: string) => `${botPath(bot)}/collaborations/${encodeURIComponent(id)}`;
const libraryItemPath = (botId: string, id: string) => `${botPath(botId)}/library/${encodeURIComponent(id)}`;
const transcriptionPath = (botId: string, id: string) => `${libraryItemPath(botId, id)}/transcription`;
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

// The same additive protocol covers creation, profile edits and workspace sync.
export function supportsBotAvatars(scope: ConnectionScope) {
  return daemonSupportsProtocol(scope, 14);
}

function requireAvatarSupport(scope: ConnectionScope, avatar: AgentBot["avatar"]) {
  if (avatar && !supportsBotAvatars(scope)) throw new DaemonError(undefined, { code: "shell_daemon_request_denied" });
}

export function supportsMessageSearch(scope: ConnectionScope) {
  return daemonSupportsProtocol(scope, 18);
}

export function supportsBotPlacement(scope: ConnectionScope) {
  return daemonSupportsProtocol(scope, 17);
}

function requireBotPlacement(scope: ConnectionScope) {
  if (!supportsBotPlacement(scope)) throw new DaemonError(undefined, { code: "shell_daemon_request_denied" });
}

export function supportsBotCapabilities(scope: ConnectionScope) {
  return daemonSupportsProtocol(scope, 11);
}

function requireBotCapabilities(scope: ConnectionScope) {
  if (!supportsBotCapabilities(scope)) throw new DaemonError(undefined, { code: "shell_daemon_request_denied" });
}

// SSE is untrusted at runtime. Keep both allowlists exhaustive as the Rust wire types evolve.
const controlStatuses = {
  running: true, stopping: true, controlled: true, paused: true, failed_to_stop: true, handing_back: true,
} satisfies Record<ScreenControl["status"], true>;
const controlFailures = {
  storage: true, executor_unavailable: true, screen_lost: true, queue_full: true,
  transition_in_progress: true, stop_unconfirmed: true, handback_unconfirmed: true,
} satisfies Record<NonNullable<ScreenControl["reason"]>, true>;

export type ScreenTransition = Exclude<ScreenCommand, { action: "assist" }>["action"];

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
  async capabilities(id: string, signal: AbortSignal | undefined, scope: ConnectionScope): Promise<BotCapabilities> {
    signal?.throwIfAborted();
    await assertActiveScope(scope);
    if (daemonHealthProtocol(scope) === undefined) await probeDaemonProtocol(scope.expectedOrigin, { pairedScope: scope, signal });
    if (!supportsBotCapabilities(scope)) return { botComputer: "unsupported" };
    return json<BotCapabilities>(`${botPath(id)}/capabilities`, signal ? { signal } : {}, scope);
  },
  async openScreen(id: string, signal: AbortSignal, scope: ConnectionScope) {
    requireBotCapabilities(scope);
    return json<BotCapabilities>(`${botPath(id)}/computer/open`, { method: "POST", signal }, scope);
  },
  async screenThumbnail(id: string, signal: AbortSignal, scope: ConnectionScope) {
    requireBotCapabilities(scope);
    return json<BotScreenPreview>(`${botPath(id)}/computer/thumbnail`, { signal }, scope);
  },
  async cancelComputerHelp(id: string, helpId: string, signal: AbortSignal, scope: ConnectionScope) {
    requireBotCapabilities(scope);
    const { status } = await request(`${botPath(id)}/computer/cancel`, {
      method: "POST", signal, body: JSON.stringify({ request: helpId }),
    }, scope);
    if (status !== 204) throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  },
  async changeScreenControl(id: string, signal: AbortSignal, scope: ConnectionScope, { connection, revision }: ScreenControl,
    change: ScreenCommand) {
    requireBotCapabilities(scope);
    const { status } = await request(`${botPath(id)}/computer/control`, {
      method: "POST", signal, body: JSON.stringify({ connection, revision, ...change }),
    }, scope);
    if (status !== 202) {
      throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
    }
  },
  controlScreen(id: string, signal: AbortSignal, scope: ConnectionScope, receive: (update: ScreenControl) => void) {
    requireBotCapabilities(scope);
    return followDaemonEvents(scope, { path: `${botPath(id)}/computer/control`, lastEventId: null }, signal, payload => {
      if (payload.kind === "connected") return;
      if (payload.event === "control" && !payload.id) {
        const state = readEventData<ScreenControl>(payload.data);
        if (typeof state?.controller === "boolean" && typeof state.connection === "string" && typeof state.revision === "string" &&
          typeof state.status === "string" && Object.hasOwn(controlStatuses, state.status) &&
          (state.reason === undefined || (typeof state.reason === "string" && Object.hasOwn(controlFailures, state.reason)))) return receive(state);
      }
      throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" });
    });
  },
  watchScreen(id: string, scope: ConnectionScope, grant: ScreenGrant | null, channel: ScreenChannel) {
    requireBotCapabilities(scope);
    return daemonCall(scope, channel.signal, {
      streamSignal: channel.signal,
      stream: handle => channel.stream(handle, id, grant),
    });
  },
  bots: (signal: AbortSignal | undefined, scope: ConnectionScope) => json<AgentBot[]>("/bots", signal ? { signal } : {}, scope),
  async spaces(signal: AbortSignal, scope: ConnectionScope) {
    requireBotPlacement(scope);
    return json<Space[]>("/spaces", { signal }, scope);
  },
  async createSpace(name: string, scope: ConnectionScope) {
    requireBotPlacement(scope);
    return json<Space>("/spaces", { method: "POST", body: JSON.stringify({ name }) }, scope);
  },
  async renameSpace(id: string, name: string, scope: ConnectionScope) {
    requireBotPlacement(scope);
    return json<Space>(spacePath(id), { method: "PATCH", body: JSON.stringify({ name }) }, scope);
  },
  async deleteSpace(id: string, scope: ConnectionScope) {
    requireBotPlacement(scope);
    await request(spacePath(id), { method: "DELETE" }, scope);
  },
  async create(name: string, scope: ConnectionScope, avatar?: AgentBot["avatar"], space?: string) {
    requireAvatarSupport(scope, avatar);
    return json<AgentBot>("/bots", { method: "POST", body: JSON.stringify({ name, avatar, space }) }, scope);
  },
  searchMessages: (search: { query: string; before: string | null; kind: "links" | "messages" }, signal: AbortSignal, scope: ConnectionScope) =>
    json<MessageSearchPage>("/conversations/search", { method: "POST", body: JSON.stringify(search), signal }, scope),
  async conversation(id: string, signal: AbortSignal | undefined, scope: ConnectionScope) {
    const snapshot = await json<WireConversationSnapshot>(botPath(id), signal ? { signal } : {}, scope);
    if (snapshot.work?.some(workNeedsProvider)) reportProviderUnconfigured(scope);
    return snapshot;
  },
  timelinePage: (id: string, before: string, limit: number, signal: AbortSignal, scope: ConnectionScope) =>
    json<WireTimelinePage>(`${botPath(id)}/timeline?${new URLSearchParams({ before, limit: String(limit) })}`, { signal }, scope),
  async updateBot(id: string, update: BotUpdate, scope: ConnectionScope) {
    requireAvatarSupport(scope, update.avatar);
    if (update.pin || update.space) requireBotPlacement(scope);
    return json<AgentBot>(botPath(id), { method: "PATCH", body: JSON.stringify(update) }, scope);
  },
  async remove(id: string, scope: ConnectionScope) { await request(botPath(id), { method: "DELETE" }, scope); },
  async pendingDeletions(signal: AbortSignal, scope: ConnectionScope) {
    const rows = await json<PendingDeletion[]>("/bot-deletions", { signal }, scope);
    if (!Array.isArray(rows) || rows.some(row => typeof row?.bot !== "string" || !["cleaning", "failed"].includes(row.state))) {
      throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" });
    }
    return rows;
  },
  async retryDeletion(id: string, scope: ConnectionScope) {
    await request(`/bot-deletions/${encodeURIComponent(id)}/retry`, { method: "POST" }, scope);
  },
  async send(id: string, text: string, selected: readonly DraftAttachment[], scope: ConnectionScope,
    submission: MessageSubmission = { requestId: crypto.randomUUID(), uploads: new Map(), controller: new AbortController() },
  ) {
    const { uploads } = submission;
    for (const item of selected) if (item instanceof File) validateAttachment(item);
    try {
      await postMessage();
    } catch (error) {
      // Admission checks requestId receipts before resolving attachments. A
      // missing reference permits one re-upload under the same keys even after
      // a timeout. Keep uncertain uploads protected from cancellation.
      if (!submission.posting || !uploads.size || !(error instanceof DaemonError &&
        error.status === 404 && error.code === "attachment_not_found")) throw error;
      for (const upload of uploads.values()) delete upload.assetId;
      delete submission.posting;
      await postMessage();
    }

    async function postMessage() {
      const { requestId, controller: { signal } } = submission;
      signal.throwIfAborted();
      const attachments = [];
      const staged: ChatUpload[] = [];
      try {
        for (const item of selected) {
          if (!(item instanceof File)) {
            attachments.push({ type: "reference", id: item.id });
            continue;
          }
          const upload = uploads.get(item) ?? { key: crypto.randomUUID() };
          uploads.set(item, upload);
          if (!upload.assetId) {
            const receipt = await agentDaemon.uploadAttachment(id, item, "chat", upload.key, signal, scope);
            upload.assetId = receipt.asset_id;
            if (!upload.mayBeCommitted) staged.push(upload);
            signal.throwIfAborted();
          }
          attachments.push({ type: "reference", id: upload.assetId });
        }
        await assertActiveScope(scope);
        signal.throwIfAborted();
      } catch (error) {
        await Promise.all(staged.map(async upload => {
          const assetId = upload.assetId;
          if (!assetId) return;
          delete upload.assetId;
          await agentDaemon.cancelUpload(id, assetId, undefined, scope).catch(() => undefined);
        }));
        throw error;
      }
      const body = JSON.stringify({ text, requestId, attachments: attachments.length ? attachments : undefined });
      const path = `${botPath(id)}/messages`;
      // A lost response can hide a commit. Only a definitive rejection of the
      // first POST can return a newly submitted stage to the composer for cleanup.
      submission.posting = true;
      const pending = [...uploads.values()].filter(upload => !upload.mayBeCommitted);
      for (const upload of pending) upload.mayBeCommitted = true;
      for (let attempt = 0; ; attempt++) {
        try {
          await request(path, { method: "POST", body, signal }, scope);
          return;
        } catch (error) {
          if (attempt === 0 && error instanceof DaemonError && error.status !== undefined &&
            error.status >= 400 && error.status < 500 && error.status !== 408) {
            for (const upload of pending) delete upload.mayBeCommitted;
          }
          if (!isRetryableMessageSendError(error)) throw error;
          const delay = messageSendRetryDelays[attempt];
          if (delay === undefined) throw new MessageSendUnconfirmed(error);
          await waitFor(delay, signal);
          signal.throwIfAborted();
          await assertActiveScope(scope).catch(() => { throw new MessageSendUnconfirmed(error); });
        }
      }
    }
  },
  async reportCardError(id: string, surfaceId: string, scope: ConnectionScope) {
    const error = { code: "RENDER_FAILED", message: "Unable to render Bot Card.", surfaceId };
    await request(`${botPath(id)}/card-errors`, { method: "POST", body: JSON.stringify({ version: "1.0", error }) }, scope);
  },
  respondToCard: (id: string, response: CardResponseRequest, scope: ConnectionScope) =>
    json<CardReceipt>(`${botPath(id)}/card-responses`, { method: "POST", body: JSON.stringify(response) }, scope),
  transcriptionStatus: (botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<TranscriptionStatus>(transcriptionPath(botId, id), { signal }, scope),
  transcriptionPlan: (botId: string, id: string, input: TranscriptionRequest, signal: AbortSignal, scope: ConnectionScope) =>
    json<TranscriptionPlan>(`${transcriptionPath(botId, id)}/plan`, { method: "POST", body: JSON.stringify(input), signal }, scope),
  requestTranscription: (botId: string, id: string, input: TranscriptionRequest, scope: ConnectionScope) =>
    json<TranscriptionStatus>(transcriptionPath(botId, id), { method: "POST", body: JSON.stringify(input) }, scope),
  async cancelTranscription(botId: string, id: string, requestId: string, scope: ConnectionScope) {
    const { status, outcome } = await request(`${transcriptionPath(botId, id)}/${encodeURIComponent(requestId)}`, { method: "DELETE" }, scope);
    if (status !== 204 || outcome.kind !== "empty") throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  },
  sourceLink: (botId: string, message: number, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<SourceLink>(`${botPath(botId)}/messages/${message}/sources/${encodeURIComponent(id)}`, { signal }, scope),
  libraryMetadata: (botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<LibraryMetadata>(libraryItemPath(botId, id), { signal }, scope),
  libraryPassage: (botId: string, id: string, documentRevision: number, locator: LibraryLocator | undefined, signal: AbortSignal, scope: ConnectionScope) =>
    json<string>(`${libraryItemPath(botId, id)}/preview`, { method: "POST", body: JSON.stringify({ documentRevision, locator }), signal }, scope),
  libraryLinkedImage: (botId: string, id: string, revision: number, signal: AbortSignal, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.previewDaemonAttachment(scope,
      `${libraryItemPath(botId, id)}/revisions/${revision}/image`, cancellationId)),
  libraryPdfPage: (botId: string, id: string, revision: number, page: number, signal: AbortSignal, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.previewDaemonAttachment(scope,
      `${libraryItemPath(botId, id)}/revisions/${revision}/pages/${page}`, cancellationId)),
  async disconnectWorkspaceLink(botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) {
    const { status, outcome } = await request(`${libraryItemPath(botId, id)}/authorization`, { method: "DELETE", signal }, scope);
    if (status !== 204 || outcome.kind !== "empty") throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
  },
  async removeLibraryItem(botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) {
    try {
      const { status, outcome } = await request(libraryItemPath(botId, id), { method: "DELETE", signal }, scope);
      if (status !== 204 || outcome.kind !== "empty") throw new DaemonError(status, { code: "shell_daemon_response_invalid" });
    } catch (error) {
      if (!(error instanceof DaemonError && error.status === 404 && error.code === "library_document_not_found")) throw error;
    }
  },
  async library(id: string, signal: AbortSignal, scope: ConnectionScope,
    { filter, query }: LibrarySearch = { filter: "all", query: "" }, cursor: string | null = null) {
    const path = `${botPath(id)}/library`;
    const params = new URLSearchParams();
    if (filter !== "all") params.set("filter", filter);
    if (cursor) params.set("cursor", cursor);
    const page = query
      ? await json<LibraryPage>(`${path}/search`, {
          method: "POST", signal, body: JSON.stringify({ query, filter, cursor: cursor ?? undefined }),
        }, scope)
      : await json<LibraryPage>(params.size ? `${path}?${params}` : path, { signal }, scope);
    if (page.bot_id !== id) throw new DaemonError(undefined, { code: "shell_daemon_response_invalid" });
    return page;
  },
  scheduledTasks: (id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<ScheduledTasksList>(`${botPath(id)}/scheduled-tasks`, { signal }, scope),
  async dismissScheduledRunFailure(botId: string, runId: string, scope: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/failures/${encodeURIComponent(runId)}`, { method: "DELETE" }, scope);
  },
  webhookSetup: (botId: string, taskId: string, scope: ConnectionScope) =>
    json<WebhookSetup>(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}/webhook`, {}, scope),
  async deleteScheduledTask(botId: string, taskId: string, scope: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, { method: "DELETE" }, scope);
  },
  async toggleScheduledTask(botId: string, taskId: string, enabled: boolean, scope: ConnectionScope) {
    await request(`${botPath(botId)}/scheduled-tasks/${encodeURIComponent(taskId)}`, {
      method: "PATCH", body: JSON.stringify({ enabled }),
    }, scope);
  },
  uploadAttachment,
  cancelUpload: (botId: string, assetId: string, signal: AbortSignal | undefined, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.cancelDaemonUpload(scope, botId, assetId, cancellationId)),
  thumbnail: (botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.previewDaemonAttachment(scope, `${attachmentPath(botId, id)}/thumbnail`, cancellationId)),
  openAttachment: (botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.openDaemonAttachment(scope, attachmentPath(botId, id), cancellationId)),
  attachment: (botId: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.previewDaemonAttachment(scope, attachmentPath(botId, id), cancellationId)),
  saveAttachment: (botId: string, id: string, filename: string, signal: AbortSignal | undefined, scope: ConnectionScope) =>
    requestAttachment(scope, signal, cancellationId => commands.downloadDaemonAttachment(scope, {
      path: attachmentPath(botId, id), filename,
    }, cancellationId)),
  async retry(id: string, messageId: number, scope: ConnectionScope) { await request(`${botPath(id)}/work/${messageId}/retry`, { method: "POST" }, scope); },
  botPermissions: (signal: AbortSignal, scope: ConnectionScope) =>
    json<BotPermissionSettings>("/settings/bot-permissions", { signal }, scope),
  saveBotPermissions: (permissions: BotPermissionSettings, scope: ConnectionScope) =>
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
    json<McpAuthorizationStart>(`${mcpAppPath(app)}/authorization`, {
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
  async collaborationAction(bot: string, id: string, version: number, action: CollaborationDecision["action"], scope: ConnectionScope) {
    await request(collaborationPath(bot, id), {
      method: "POST", body: JSON.stringify({ version, action } satisfies CollaborationDecision),
    }, scope);
  },
  collaborationDestination: (bot: string, id: string, signal: AbortSignal, scope: ConnectionScope) =>
    json<SourceLink>(`${collaborationPath(bot, id)}/destination`, { signal }, scope),
  async respondApproval(id: string, approval: string, decision: ApprovalDecision, scope: ConnectionScope) {
    await request(`${botPath(id)}/approvals/${encodeURIComponent(approval)}`, {
      method: "POST", body: JSON.stringify({ decision }),
    }, scope);
  },
  settings: (signal: AbortSignal | undefined, scope: ConnectionScope) => json<AgentSettings>("/settings", signal ? { signal } : {}, scope),
  saveSettings: (settings: { provider: Provider; model: string; apiKey?: string }, confirmed: boolean, scope: ConnectionScope) =>
    json<AgentSettings>(switchPath("/settings", confirmed), { method: "PUT", body: JSON.stringify(settings) }, scope),
  providerConfigurations: (signal: AbortSignal, scope: ConnectionScope) => json<ProviderConfigurations>(providersPath, { signal }, scope),
  providerModels: (connection: ProviderConnection & { id?: string }, signal: AbortSignal, scope: ConnectionScope) =>
    json<ProviderModels>(`${providersPath}/models`, { method: "POST", body: JSON.stringify(connection), signal }, scope),
  saveProviderConfiguration: (configuration: ProviderConfigurationUpdate, edit: Pick<ProviderConfiguration, "id" | "revision"> | undefined, confirmed: boolean, scope: ConnectionScope) =>
    json<ProviderConfigurations>(switchPath(edit ? providerPath(edit.id) : providersPath, confirmed), {
      method: edit ? "PUT" : "POST",
      body: JSON.stringify(edit ? { ...configuration, revision: edit.revision } : configuration),
    }, scope),
  activateProviderConfiguration: (id: string, confirmed: boolean, scope: ConnectionScope) =>
    json<ProviderConfigurations>(switchPath(`${providerPath(id)}/activate`, confirmed), { method: "POST" }, scope),
};

type DurableConversationFrame = { id: string; event: string; data: unknown };
type ActivityStatusFrame = { id?: never; event: "activity_status"; data: ActivityStatusUpdate | null };
type NativeDesktopConsentFrame = { id?: never; event: "native_desktop_consent"; data: boolean };
type TransientTurnErrorFrame = { id?: never; event: "error"; data: unknown };
export type ConversationFrame = DurableConversationFrame
  | ActivityStatusFrame | NativeDesktopConsentFrame | TransientTurnErrorFrame
  | { id?: never; event: "chat_wait"; data: ChatWait | null }
  | { id?: never; event: "caught_up"; data: null };
export type ConversationSyncFrame =
  | { event: "conversation_previews"; data: ConversationPreview[] }
  | { event: "device_notification"; data: DeviceNotification }
  | { event: "credential_request"; data: CredentialRequest }
  | { event: "caught_up" }
  | { event: "bot_list_changed" }
  | { event: "library_changed"; data: LibraryChanged }
  | { event: "bot_profile_changed"; data: string };

export async function followConversation(
  botId: string,
  cursor: string,
  signal: AbortSignal,
  connected: () => void,
  received: (frame: ConversationFrame) => void,
  scope: ConnectionScope,
): Promise<void> {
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
        if (item?.kind === "message" && itemWork(item).some(workNeedsProvider)) reportProviderUnconfigured(scope);
      } else if (event === "error" && decodeDaemonProblem(payload)?.code === "provider_unconfigured") {
        reportProviderUnconfigured(scope);
      }
      received({ id, event, data: payload });
      cursor = id;
    } else if (event === "caught_up") {
      received({ event, data: null });
    } else if (event === "chat_wait") {
      received({ event, data: readEventData<ChatWait | null>(data) });
    } else if (event === "activity_status") {
      received({ event, data: readEventData<ActivityStatusFrame["data"]>(data) });
    } else if (event === "native_desktop_consent") {
      received({ event, data: readEventData<NativeDesktopConsentFrame["data"]>(data) });
    } else if (event === "error") {
      received({ event, data: readStreamError(data, scope) });
    }
  });
}

export async function probePairedDaemonProtocol(signal: AbortSignal, scope: ConnectionScope): Promise<true> {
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
    if (event === "caught_up" || event === "bot_list_changed") received({ event });
    else if (event === "conversation_previews") received({ event, data: readEventData<ConversationPreview[]>(data) });
    else if (event === "bot_profile_changed") received({ event, data: readEventData<string>(data) });
    else if (event === "library_changed") received({ event, data: readEventData<LibraryChanged>(data) });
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
  const stop = new AbortController();
  const streamSignal = AbortSignal.any([signal, stop.signal]);
  await daemonCall(scope, signal, {
    streamSignal,
    stream: async handle => {
      const frames = new Channel<StreamFrame>();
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
      try {
        return await commands.streamDaemonEvents(handle, request, frames);
      } finally {
        frames.onmessage = () => {};
      }
    },
  });
}
