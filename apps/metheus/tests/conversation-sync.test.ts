import { expect, spyOn, test } from "bun:test";
import { agentDaemon, followMessageHistory, type AgentBot, type AgentMessage, type DeviceNotification, type ToolProgress } from "../src/lib/agentDaemon.ts";
import { syncConversations } from "../src/lib/conversationSync.ts";
import {
  applyConversationFrame,
  createConversationFeed,
  conversationFeed,
  receiveSharedMessage,
  receiveCredentialRequest,
  reconcileConversationSnapshot,
  selectConversationTimeline,
  selectOrderedMessages,
  type ConversationFeed,
} from "../src/lib/conversationSession.ts";
import type { CredentialRequest } from "../src/lib/credentialRequests.ts";
import type { Shell } from "../src/lib/shell.ts";

const bot: AgentBot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
const user: AgentMessage = { id: 5, role: "user", text: "Check the draft." };
const reply: AgentMessage = { id: 9, role: "assistant", text: "The draft reads well." };

test("overlapping history and reply deliveries show each message once in commit order", () => {
  const feed = createConversationFeed();
  applyConversationFrame(feed, { id: "21", event: "committed", data: reply });
  reconcileConversationSnapshot(feed, { bot, messages: [user, reply] });
  reconcileConversationSnapshot(feed, { bot, messages: [user] });

  expect(selectOrderedMessages(feed)).toEqual([user, reply]);
});

test("a failed tool stays before its original reply when later messages arrive", () => {
  const feed = createConversationFeed();
  const later: AgentMessage = { id: 12, role: "user", text: "What is scheduled for today?" };
  const laterReply: AgentMessage = { id: 13, role: "assistant", text: "Nothing yet." };
  const tool: ToolProgress = { id: "attempt", name: "web_fetch", status: "running" };
  const failure: ToolProgress = { ...tool, status: "failed", retry: { desktop: false, outcomeUnknown: false } };

  // Global sync can populate Message History before the Conversation event stream replays.
  reconcileConversationSnapshot(feed, { bot, messages: [user, reply, later, laterReply] });
  applyConversationFrame(feed, { id: "15", event: "work", data: { messageId: user.id, status: "queued" } });
  applyConversationFrame(feed, { id: "17", event: "tool", data: tool });
  applyConversationFrame(feed, { id: "21", event: "committed", data: reply });
  applyConversationFrame(feed, { id: "22", event: "work", data: { messageId: later.id, status: "queued" } });
  applyConversationFrame(feed, { id: "24", event: "committed", data: laterReply });
  applyConversationFrame(feed, { id: "25", event: "tool", data: failure });

  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "message", message: user },
    { kind: "tools", tools: [failure] },
    { kind: "message", message: reply },
    { kind: "message", message: later },
    { kind: "message", message: laterReply },
  ]);
});

test("new tools remain visible while waiting for their reply", () => {
  const feed = createConversationFeed();
  const tool: ToolProgress = { id: "attempt", name: "scheduled_tasks", status: "running" };
  applyConversationFrame(feed, { id: "21", event: "committed", data: reply });
  applyConversationFrame(feed, { id: "23", event: "tool", data: tool });

  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "message", message: reply },
    { kind: "tools", tools: [tool] },
  ]);
});

test("startup and reconnect replay from the last processed message before live delivery", async () => {
  const controller = new AbortController();
  const report: AgentMessage = { id: 12, role: "assistant", text: "A new finding." };
  const baseUrl = "https://daemon.example";
  const marker = "event: caught_up\ndata: null\n\n";
  const event = (botId: string, message: AgentMessage) =>
    `id: ${message.id}\nevent: message\ndata: ${JSON.stringify({ botId, message })}\n\n`;
  const alert = (sequence: string, kind: DeviceNotification["kind"]) =>
    `event: device_notification\ndata: ${JSON.stringify({ sequence, botName: "Another Bot", kind })}\n\n`;
  const liveAlert = alert("120", "approval_required");
  const sse = (body: string) => new Response(body, { headers: { "content-type": "text/event-stream" } });
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch");
  fetcher.mockResolvedValue(sse(""))
    .mockResolvedValueOnce(sse(alert("100", "background_result") + event(bot.id, user) + marker + liveAlert))
    .mockResolvedValueOnce(sse(
      event(bot.id, user) + event(bot.id, reply) + alert("121", "actionable_failure")
      + marker + liveAlert + alert("121", "actionable_failure")
      + alert("122", "background_result") + event("another-bot", report),
    ));
  const deliveries: [id: string, phase: string][] = [];
  const notifications: DeviceNotification[] = [];

  try {
    await syncConversations(
      (cursor, signal, receive) => followMessageHistory(baseUrl, cursor, signal, receive),
      AbortSignal.any([controller.signal, AbortSignal.timeout(2000)]),
      {
        receive: frame => {
          deliveries.push([frame.id, frame.phase]);
          if (frame.id === "12") controller.abort();
        },
        notify: notification => notifications.push(notification),
        reconnectDelayMs: 0,
      },
    );
    expect(fetcher.mock.calls.map(([url, options]) => {
      const headers = new Headers(options?.headers);
      return [url, headers.get("Authorization"), headers.get("Last-Event-ID")];
    })).toEqual([
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "0"],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "5"],
    ]);
    expect(deliveries).toEqual([["5", "replay"], ["9", "replay"], ["12", "live"]]);
    expect(notifications).toEqual([
      { sequence: "120", botName: "Another Bot", kind: "approval_required" },
      { sequence: "122", botName: "Another Bot", kind: "background_result" },
    ]);
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});

test("a live message is available before its Conversation is opened", () => {
  const feeds = new Map<string, ConversationFeed>();
  const open = conversationFeed(feeds, "open-bot");
  receiveSharedMessage(feeds, { botId: bot.id, message: reply });

  expect(selectOrderedMessages(open)).toEqual([]);
  const openedLater = conversationFeed(feeds, bot.id);
  expect(selectOrderedMessages(openedLater)).toEqual([reply]);
  expect(openedLater.cursor).toBe("0");

  reconcileConversationSnapshot(openedLater, { bot, messages: [user, reply] });
  applyConversationFrame(openedLater, { id: "21", event: "committed", data: reply });
  receiveSharedMessage(feeds, { botId: bot.id, message: reply });
  expect(selectOrderedMessages(openedLater)).toEqual([user, reply]);
});

test("paired desktop catches up on other Bots and keeps terminal requests closed", async () => {
  const controller = new AbortController();
  const baseUrl = "https://daemon.example";
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = { service: {
    baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing",
  } } as Shell;
  const request = (id: string, bot: string): CredentialRequest => ({
    id, bot, status: "pending", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  });
  const pending = request("missed", "other-bot");
  const terminals = (["fulfilled", "declined", "stale"] as const).map(status => ({
    ...request(status, `bot-${status}`), status,
  }));
  const address = { sequence: "50", kind: "credential_request_required", botName: "Other Bot", bot: pending.bot, requestId: pending.id } as const;
  const marker = "event: caught_up\ndata: null\n\n";
  const encode = (event: string, data: unknown) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
  const encoder = new TextEncoder();
  let live!: ReadableStreamDefaultController<Uint8Array>;
  let connections = 0;
  const snapshot = Promise.withResolvers<void>();
  const feeds = new Map<string, ConversationFeed>();
  const replayed = { ...request("already-settled", "replayed-bot"), status: "fulfilled" } as const;
  applyConversationFrame(conversationFeed(feeds, replayed.bot), { id: "14", event: "credential_request", data: replayed });
  const notifications: DeviceNotification[] = [];
  const snapshotStarted = Promise.withResolvers<void>();
  const terminalsReceived = Promise.withResolvers<void>();
  let attention: ReadonlyMap<string, CredentialRequest> = new Map();
  const reconnected = Promise.withResolvers<void>();
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, options) => {
    expect(new Headers(options?.headers).get("Authorization")).toBe("Bearer fixture-pairing");
    if (url === `${baseUrl}/conversations/events`) {
      connections += 1;
      const body = new ReadableStream<Uint8Array>({ start(stream) {
        stream.enqueue(encoder.encode(marker + encode("device_notification", address).repeat(2)));
        if (connections === 1) stream.close();
        else live = stream;
      } });
      return new Response(body, { headers: { "content-type": "text/event-stream" } });
    }
    const bots = [pending, replayed, ...terminals];
    if (url === `${baseUrl}/bots`) return Response.json(connections === 1 ? [] : bots.map(({ bot }) => ({ id: bot })));
    const requested = bots.find(({ bot }) => url === `${baseUrl}/bots/${bot}/credential-requests?status=pending`);
    if (!requested) throw new Error(`Unexpected request to ${url}`);
    snapshotStarted.resolve();
    await snapshot.promise;
    return Response.json([{ ...requested, status: "pending" }]);
  }) as typeof fetch);
  try {
    const sync = syncConversations(
      (cursor, signal, receive) => followMessageHistory(baseUrl, cursor, signal, receive),
      AbortSignal.any([controller.signal, AbortSignal.timeout(2000)]),
      {
        receive: () => {}, notify: notification => notifications.push(notification), reconnectDelayMs: 0,
        credentials: {
          loadPending: signal => agentDaemon.pendingCredentialRequests(baseUrl, signal),
          receive: update => {
            const pending = receiveCredentialRequest(feeds, update);
            if (update.status === "stale") terminalsReceived.resolve();
            return pending;
          },
          attention: requests => {
            attention = requests;
            if (requests.get(pending.bot)?.id === pending.id) reconnected.resolve();
          },
        },
      },
    );
    await snapshotStarted.promise;
    // Deliver live terminal states while the reconnect snapshot is still in flight.
    live.enqueue(encoder.encode(terminals.map(update => encode("credential_request", update)).join("")));
    await terminalsReceived.promise;
    snapshot.resolve();
    await reconnected.promise;
    expect(notifications).toEqual([address]);
    expect([...attention.values()]).toEqual([pending]);
    const feed = conversationFeed(feeds, pending.bot);
    expect([...feed.credentialRequests.values()]).toEqual([pending]);
    expect(applyConversationFrame(feed, { id: "81", event: "credential_request", data: pending }).changed).toBe(false);
    for (const terminal of terminals) {
      const feed = conversationFeed(feeds, terminal.bot);
      expect(applyConversationFrame(feed, { id: "90", event: "credential_request", data: { ...terminal, status: "pending" } }).changed).toBe(false);
      expect([...feed.credentialRequests.values()]).toEqual([terminal]);
    }
    live.close();
    controller.abort();
    await sync;
  } finally {
    controller.abort();
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});

test("reconnect restores unresolved credential recovery without replaying native notifications", async () => {
  const controller = new AbortController();
  const missed = { bot: "reports", botName: "Reports", toolId: "missed" };
  const settled = { bot: "reports", botName: "Reports", toolId: "settled" };
  const snapshots: unknown[] = [];
  let connections = 0;
  await syncConversations(async (_, _signal, receive) => {
    ++connections;
    receive({ event: "caught_up" });
    await Promise.resolve();
  }, AbortSignal.any([controller.signal, AbortSignal.timeout(1000)]), {
    receive: () => {},
    notify: () => { throw new Error("A recovery snapshot must not show another Device Notification"); },
    reconnectDelayMs: 0,
    recoveries: {
      loadPending: async () => connections === 1 ? [settled] : [missed],
      attention: pending => {
        snapshots.push(pending);
        if (connections === 2) controller.abort();
      },
    },
  });
  expect(snapshots).toEqual([[settled], [missed]]);
});
