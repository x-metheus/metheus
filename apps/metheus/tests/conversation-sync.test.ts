import { expect, spyOn, test } from "bun:test";
import { followMessageHistory, type AgentBot, type AgentMessage, type DeviceNotification, type ToolProgress } from "../src/lib/agentDaemon.ts";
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
