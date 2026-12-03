import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { agentDaemon, followMessageHistory, type AgentBot, type AgentMessage, type DeviceNotification, type ToolProgress } from "../src/lib/agentDaemon.ts";
import { syncConversations } from "../src/lib/conversationSync.ts";
import {
  applyConversationFrame,
  createConversationFeed,
  conversationFeed,
  receiveSharedMessage,
  reconcileConversationSnapshot,
  selectConversationTimeline,
  selectOrderedMessages,
  type ConversationFeed,
} from "../src/lib/conversationSession.ts";
import { clearProtocolMismatch, protocolMismatch } from "../src/lib/daemonProtocol.ts";
import { connectionState, pairService } from "../src/lib/pairing.ts";
import type { Shell } from "../src/lib/shell.ts";

const protocol = { version: 1, header: "x-metheus-protocol-version" };
const service = "metheus-agent-daemon";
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
  const otherUrl = "https://other-daemon.example";
  const marker = "event: caught_up\ndata: null\n\n";
  const event = (botId: string, message: AgentMessage) =>
    `id: ${message.id}\nevent: message\ndata: ${JSON.stringify({ botId, message })}\n\n`;
  const alert = (sequence: string, kind: DeviceNotification["kind"]) =>
    `event: device_notification\ndata: ${JSON.stringify({ sequence, botName: "Another Bot", kind })}\n\n`;
  const liveAlert = alert("120", "approval_required");
  const sse = (body: string) => new Response(body, { headers: { "content-type": "text/event-stream" } });
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol,
    service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing", status: () => ({ revoked: false }) },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch");
  let streams = 0;
  fetcher.mockImplementation((async (url: string | URL | Request) => String(url) === `${otherUrl}/health`
    ? Response.json({ service, protocolVersion: 0 })
    : String(url) === `${baseUrl}/bots` ? Response.json([bot])
    : String(url).endsWith("/health") ? Response.json({ service, protocolVersion: 1 })
    : sse(++streams === 1
      ? alert("100", "background_result") + event(bot.id, user) + marker + liveAlert
      : event(bot.id, user) + event(bot.id, reply) + alert("121", "actionable_failure")
        + marker + liveAlert + alert("121", "actionable_failure")
        + alert("122", "background_result") + event("another-bot", report))) as typeof fetch);
  const deliveries: [id: string, phase: string][] = [];
  const notifications: DeviceNotification[] = [];

  try {
    for (let attempt = 0; attempt < 2; attempt++) {
      await pairService({ serviceUrl: otherUrl, code: "pairing-code" });
      expect(connectionState()).toMatchObject({ paired: true, pending: false, serviceUrl: baseUrl });
      expect(connectionState().message).toContain("different protocol versions");
      expect(await agentDaemon.bots()).toEqual([bot]);
    }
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
      return [url, headers.get("Authorization"), headers.get("Last-Event-ID"), headers.get("x-metheus-protocol-version")];
    })).toEqual([
      [`${otherUrl}/health`, null, null, null],
      [`${baseUrl}/bots`, "Bearer fixture-pairing", null, "1"],
      [`${otherUrl}/health`, null, null, null],
      [`${baseUrl}/bots`, "Bearer fixture-pairing", null, "1"],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "0", "1"],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "5", "1"],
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

test.each([
  { name: "version-0 remote on first stream connection", local: false, reconnect: false, health: {}, version: 0, guidance: "on the host" },
  { name: "version-0 local on first stream connection", local: true, reconnect: false, health: {}, version: 0, guidance: "Stop the running Agent Daemon" },
  { name: "newer daemon on reconnect", local: false, reconnect: true, health: { protocolVersion: 2 }, version: 2, guidance: "Check for updates" },
])("$name blocks the desktop", async ({ local, reconnect, health, version, guidance }) => {
  const baseUrl = local ? "http://127.0.0.1:8765" : "https://daemon.example";
  const daemon = { baseUrl: "http://127.0.0.1:8765", paired: local, autostart: true } as Shell["agentDaemon"];
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = { protocol, service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing" } } as Shell;
  const fetcher = spyOn(globalThis, "fetch");
  if (reconnect) {
    fetcher.mockResolvedValueOnce(Response.json({ service, protocolVersion: 1 }))
      .mockResolvedValueOnce(new Response("", { headers: { "content-type": "text/event-stream" } }));
  }
  fetcher.mockImplementation((async (url: string | URL | Request) => {
    if (String(url) !== `${baseUrl}/health`) throw new Error("An incompatible daemon must not receive an authenticated request");
    return Response.json({ service, ...health });
  }) as typeof fetch);
  try {
    await syncConversations(
      (cursor, signal, receive) => followMessageHistory(baseUrl, cursor, signal, receive),
      AbortSignal.timeout(1000),
      { receive: () => {}, reconnectDelayMs: 0 },
    );
    const html = renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient() },
      createElement(AgentDesktop, { daemon, paired: true, baseUrl })));
    expect(html).toContain(guidance);
    expect(html).toContain(`>Protocol ${version}<`);
    expect(html).not.toContain("New Bot");
    expect(html).not.toContain("Connect to an Agent Daemon");
    expect(fetcher.mock.calls.map(([url]) => url)).toEqual(reconnect
      ? [`${baseUrl}/health`, `${baseUrl}/conversations/events`, `${baseUrl}/health`]
      : [`${baseUrl}/health`]);
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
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
