import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window } from "happy-dom";
import { act, Children, createElement, Fragment, isValidElement, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import botCardVectors from "../../agent-daemon/tests/fixtures/bot-cards.json";
import { AgentConversationView, BotQuestionCard, ConversationMessage } from "../src/components/AgentConversation.tsx";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { agentDaemon, followMessageHistory, type AgentBot, type AgentMessage, type AgentWork, type CardResponseRequest, type ConversationFrame, type ConversationItem, type ConversationSnapshot, type DeviceNotification, type DisplayBotCard, type ToolProgress } from "../src/lib/agentDaemon.ts";
import { AgentMessageAttachments } from "../src/components/AgentMessageAttachments.tsx";
import { syncConversations } from "../src/lib/conversationSync.ts";
import {
  applyConversationFrame,
  createConversationFeed,
  conversationFeed,
  loadEarlierTimelinePage,
  receiveSharedMessage,
  receiveCredentialRequest,
  reconcileConversationSnapshot,
  selectConversationTimeline,
  selectOrderedMessages,
  submitCardResponse,
  type ConversationFeed,
} from "../src/lib/conversationSession.ts";
import type { CredentialRequest } from "../src/lib/credentialRequests.ts";
import { clearProtocolMismatch, protocolMismatch } from "../src/lib/daemonProtocol.ts";
import { connectionState, pairService } from "../src/lib/pairing.ts";
import type { Shell } from "../src/lib/shell.ts";

const protocol = { version: 3, header: "x-metheus-protocol-version" };
const service = "metheus-agent-daemon";
const bot: AgentBot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
const user: AgentMessage = { id: 5, role: "user", text: "Check the draft." };
const reply: AgentMessage = { id: 9, role: "assistant", text: "The draft reads well." };

const card = {
  kind: "question",
  id: "00000000-0000-4000-8000-000000000001",
  question: {
    id: "tone", prompt: "Which tone should I use?", kind: "single", required: true,
    options: [{ id: "formal", label: "Formal" }, { id: "casual", label: "Casual" }],
  },
} as const;
const question: AgentMessage = { id: 10, role: "assistant", text: "", cards: [card] };
const selection = {
  card: { messageId: question.id, cardId: card.id },
  selection: { questionId: "tone", optionId: "formal" },
};
const answer: AgentMessage = {
  id: 11, role: "user", text: "Internal Card Response representation",
  cardResponse: { ...selection, enteredValues: {}, botAuthored: { prompt: card.question.prompt, optionLabel: "Formal" } },
};
const plain: AgentMessage = { id: 12, role: "user", text: "Actually, just check the spelling." };

function messageSnapshot(messages: AgentMessage[], cursor = "21"): ConversationSnapshot {
  return {
    bot, cursor, hasEarlier: false, unsettled: [], work: [], provisional: [],
    items: messages.map((message, index) => ({ kind: "message", message, position: String(index + 1), settled: true })),
  };
}

function itemFrame(id: string, item: ConversationItem): ConversationFrame {
  return { id, event: "item", data: item };
}

function messageFrame(id: string, position: string, message: AgentMessage, work?: AgentWork): ConversationFrame {
  const settled = work ? work.status === "completed" || work.status === "failed" : !message.cards?.some(card => card.kind === "question");
  return itemFrame(id, { kind: "message", position, message, settled, ...(work && { work }) });
}

function conversationMarkup(feed: ConversationFeed) {
  return renderToStaticMarkup(createElement(AgentConversationView, {
    bot, feed, onMissing: () => {}, onScheduledTasksChanged: () => {}, target: undefined,
  }));
}

test("a committed Bot Question can be answered or skipped by the next user input", () => {
  const feed = createConversationFeed();
  applyConversationFrame(feed, messageFrame("21", "6", question));
  const pending = conversationMarkup(feed);
  expect(pending).toContain(card.question.prompt);
  expect(pending).toContain("Answers are sent to the Bot and kept in the Conversation.");
  expect(pending).toContain(">Formal</button>");
  expect(pending).toContain(">Casual</button>");

  const snapshot = messageSnapshot([question, plain]);
  snapshot.items[1]!.position = "4";
  reconcileConversationSnapshot(feed, snapshot);
  const skipped = conversationMarkup(feed);
  expect(skipped).toContain(">Skipped<");
  expect(skipped).toMatch(/<button\b[^>]*\bdisabled=""[^>]*>Formal<\/button>/);

  // The response committed before the plain message, even though it arrived later.
  applyConversationFrame(feed, messageFrame("22", "3", answer, { messageId: answer.id, status: "queued" }));
  applyConversationFrame(feed, messageFrame("23", "3", answer, { messageId: answer.id, status: "interrupted" }));
  const answered = conversationMarkup(feed);
  expect(answered).toContain(">Formal<");
  expect(answered).not.toContain("Casual");
  expect(answered).not.toContain(answer.text);
  expect(answered).toContain("Retry interrupted work");
});

test.each(["shared first", "per-Bot first"])("Card Response deliveries converge with %s", async order => {
  const feeds = new Map<string, ConversationFeed>();
  const feed = conversationFeed(feeds, bot.id);
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const receipt = Promise.withResolvers<AgentMessage>();
  const submitting = submitCardResponse(feed, selection, () => receipt.promise);
  const shared = () => receiveSharedMessage(feeds, { botId: bot.id, message: answer });
  const perBot = () => applyConversationFrame(feed, messageFrame("22", "2", answer));
  const deliveries = order === "shared first" ? [shared, perBot] : [perBot, shared];

  for (const deliver of deliveries) deliver();
  receipt.reject(new TypeError("Connection lost"));
  await submitting;

  expect(feed.cardSubmission).toBeUndefined();
  expect(feed.failure).toBe("");
  expect(selectOrderedMessages(feed)).toEqual([question, answer]);
  const rendered = conversationMarkup(feed);
  expect(rendered).toContain(">Formal<");
  expect(rendered).not.toContain("Skipped");
  expect(rendered).not.toContain(answer.text);
});

type OptionButton = { children?: ReactNode; disabled?: boolean; onClick?: () => Promise<void> };

function optionButton(node: ReactNode, label: string): OptionButton | undefined {
  for (const child of Children.toArray(node)) {
    if (!isValidElement<OptionButton>(child)) continue;
    if (child.props.children === label && child.props.onClick) return child.props;
    const option = optionButton(child.props.children, label);
    if (option) return option;
  }
}

test("tapping a Bot Question submits immediately and retrying a lost acknowledgment keeps the original choice", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol, service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const lost = Promise.withResolvers<Response>();
  const fetcher = spyOn(globalThis, "fetch");
  fetcher.mockReturnValueOnce(lost.promise);
  fetcher.mockResolvedValueOnce(Response.json(answer, { status: 202 }));

  const renderQuestion = () => BotQuestionCard({
    question: { card, messageId: question.id, outcome: "pending" },
    disabled: Boolean(feed.cardSubmission?.submitting), attempt: feed.cardSubmission?.request,
    respond: input => submitCardResponse(feed, input, request => agentDaemon.respondToCard(bot.id, request)),
  });
  try {
    const first = optionButton(renderQuestion(), "Formal");
    expect(first?.disabled).toBe(false);
    const submitting = first?.onClick?.();
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(optionButton(renderQuestion(), "Casual")?.disabled).toBe(true);
    lost.reject(new TypeError("Connection lost"));
    await submitting;
    expect(conversationMarkup(feed)).toContain("Could not confirm the answer.");

    const other = optionButton(renderQuestion(), "Casual");
    expect(other?.disabled).toBe(true);
    await other?.onClick?.();
    expect(fetcher).toHaveBeenCalledTimes(1);
    await optionButton(renderQuestion(), "Retry Formal")?.onClick?.();

    const requests = fetcher.mock.calls.map(([url, options]) => {
      expect(url).toBe("https://daemon.example/bots/bot/card-responses");
      expect(options?.method).toBe("POST");
      return JSON.parse(String(options?.body)) as CardResponseRequest;
    });
    expect(requests).toHaveLength(2);
    expect(requests[0]).toEqual({ ...selection, requestId: expect.stringMatching(/^[a-f\d-]{36}$/) });
    expect(requests[1]).toEqual(requests[0]);
    expect(conversationMarkup(feed)).toContain(">Formal<");
    applyConversationFrame(feed, messageFrame("22", "2", answer));
    expect(selectOrderedMessages(feed)).toEqual([question, answer]);
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});

test("live messages and duties update from the snapshot cursor", () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([user, reply]));
  applyConversationFrame(feed, messageFrame("22", "3", plain, { messageId: plain.id, status: "queued" }));
  applyConversationFrame(feed, { id: "23", event: "bot", data: { ...bot, duties: "Proofread release notes." } });
  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "message", message: user }, { kind: "message", message: reply }, { kind: "message", message: plain },
  ]);
  expect(conversationMarkup(feed)).toContain("Proofread release notes.");
  expect(feed.cursor).toBe("23");
});

test.each(["committed", "error"])("%s clears only its Turn and drops late fragments", event => {
  const feed = createConversationFeed();
  const turnId = "00000000-0000-4000-8000-000000000002";
  const otherId = "00000000-0000-4000-8000-000000000003";
  reconcileConversationSnapshot(feed, {
    ...messageSnapshot([user]),
    provisional: [{ turnId, text: "First partial reply" }],
  });
  expect(conversationMarkup(feed)).toContain("First partial reply");

  applyConversationFrame(feed, { event: "fragment", data: { turnId, text: " continues" } });
  applyConversationFrame(feed, { event: "fragment", data: { turnId: otherId, text: "Second partial reply" } });
  expect(conversationMarkup(feed)).toContain("First partial reply continues");
  expect(feed.cursor).toBe("21");

  const data = event === "committed" ? { ...reply, turnId } : { turnId, message: "Reply failed" };
  applyConversationFrame(feed, { id: "22", event, data });
  expect(applyConversationFrame(feed, { event: "fragment", data: { turnId, text: "Late text" } })).toBe(false);
  const rendered = conversationMarkup(feed);
  expect(rendered).not.toContain("First partial reply");
  expect(rendered).not.toContain("Late text");
  expect(rendered).toContain("Second partial reply");
});

test("an older Timeline page uses the oldest loaded position and promotes pending items once", async () => {
  const feed = createConversationFeed();
  const snapshot = messageSnapshot([reply]);
  const recentTool = { id: "recent-tool", name: "read", status: "completed" } as const;
  snapshot.items[0]!.position = "9007199254740994";
  snapshot.items.unshift({ kind: "tool", position: "9007199254740993", settled: true, tool: recentTool });
  snapshot.hasEarlier = true;
  const tool = { id: "older-tool", name: "read", status: "running" } as const;
  snapshot.unsettled = [{ kind: "tool", position: "2", settled: false, tool }];
  reconcileConversationSnapshot(feed, snapshot);

  const page = Promise.withResolvers<Pick<ConversationSnapshot, "items" | "hasEarlier">>();
  let requests = 0;
  const fetchPage = (before: string, limit: number) => {
    expect(before).toBe("9007199254740993");
    expect(limit).toBe(30);
    requests++;
    return page.promise;
  };
  const loading = loadEarlierTimelinePage(feed, fetchPage);
  await loadEarlierTimelinePage(feed, fetchPage);
  const completed = { ...tool, status: "completed" } as const;
  applyConversationFrame(feed, itemFrame("22", { kind: "tool", position: "2", settled: true, tool: completed }));
  page.resolve({ items: [snapshot.unsettled[0]!], hasEarlier: false });
  await loading;
  await loadEarlierTimelinePage(feed, fetchPage);

  expect(requests).toBe(1);
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "tools", tools: [completed] }, { kind: "tools", tools: [recentTool] }, { kind: "message", message: reply },
  ]);
});

test.each(botCardVectors)("Bot Card catalog classifies $name in the Conversation", async vector => {
  const browser = new Window();
  const container = browser.document.createElement("div") as unknown as HTMLElement;
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const originalWindow = environment.window;
  const originalAct = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.window = browser as unknown as typeof window;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(container);
  try {
    const { summary, components, data } = vector.card;
    const surfaceId = `fixture-${vector.name.replaceAll(" ", "-")}`;
    const dataModel = { ...data, largeNumber: 1e20, padding: "" };
    const displayCard: DisplayBotCard = {
      kind: "bot_card", id: surfaceId, summary, catalogVersion: 1,
      messages: [
        { version: "1.0", createSurface: { surfaceId, catalogId: "https://metheus.app/bot-card/v1" } },
        { version: "1.0", updateComponents: { surfaceId, components: components.map(({ id, component, properties }) => ({ id, component, ...properties })) } },
        { version: "1.0", updateDataModel: { surfaceId, path: "/", value: dataModel } },
      ],
    };
    const message: AgentMessage = {
      ...reply, text: "", cards: vector.name === "display summary" ? [displayCard, card] : [displayCard],
    };
    if (vector.name === "display summary") {
      // The stored JSON uses scientific notation for this number. JS expands it after sync.
      const stored = JSON.stringify(displayCard).replace("100000000000000000000", "1e+20");
      dataModel.padding = "x".repeat(64 * 1024 - stored.length);
    }
    const feeds = new Map<string, ConversationFeed>();
    receiveSharedMessage(feeds, { botId: bot.id, message });
    const feed = conversationFeed(feeds, bot.id);
    const render = async () => {
      await act(async () => root.render(createElement(Fragment, null, selectOrderedMessages(feed).map(
        entry => createElement(ConversationMessage, { key: entry.id, message: entry }),
      ))));
      return container.querySelector(`[aria-label="${summary}"]`);
    };
    const before = await render();
    if (vector.error) {
      expect(before).toBeNull();
      return;
    }
    expect(before).not.toBeNull();
    if (vector.name !== "display summary") return;
    expect(before?.querySelector("strong")?.textContent).toBe("Build results");
    expect(before?.textContent).toContain("Preview chart");
    expect(before?.querySelector("img")).toBeNull();
    expect(before?.textContent).toContain("Checks42Passing");
    const display = before?.innerHTML;

    applyConversationFrame(feed, messageFrame("21", "2", message));
    reconcileConversationSnapshot(feed, messageSnapshot([user, message, { ...user, id: 12, text: "Thanks." }]));
    const after = await render();
    expect(container.textContent).toContain("Thanks.");
    expect(after).toBe(before);
    expect(after?.innerHTML).toBe(display);
    expect(selectConversationTimeline(feed)).toContainEqual({
      kind: "message", message, questions: [{ card, messageId: message.id, outcome: "skipped" }],
    });
  } finally {
    await act(async () => root.unmount());
    environment.window = originalWindow;
    if (originalAct === undefined) delete environment.IS_REACT_ACT_ENVIRONMENT;
    else environment.IS_REACT_ACT_ENVIRONMENT = originalAct;
    await browser.happyDOM.abort();
  }
});

test("a failed tool stays before its original reply when later messages arrive", () => {
  const feed = createConversationFeed();
  const later: AgentMessage = { id: 12, role: "user", text: "What is scheduled for today?" };
  const laterReply: AgentMessage = { id: 13, role: "assistant", text: "Nothing yet." };
  const tool: ToolProgress = { id: "attempt", name: "web_fetch", status: "running" };
  const failure: ToolProgress = { ...tool, status: "failed", retry: { desktop: false, outcomeUnknown: false } };

  const snapshot = messageSnapshot([user, reply], "21");
  snapshot.items.splice(1, 0, { position: "2", kind: "tool", tool, settled: false });
  snapshot.items[2]!.position = "3";
  reconcileConversationSnapshot(feed, snapshot);
  applyConversationFrame(feed, messageFrame("22", "4", later));
  applyConversationFrame(feed, messageFrame("24", "5", laterReply));
  applyConversationFrame(feed, itemFrame("25", { kind: "tool", position: "2", settled: true, tool: failure }));

  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "message", message: user },
    { kind: "tools", tools: [failure] },
    { kind: "message", message: reply },
    { kind: "message", message: later },
    { kind: "message", message: laterReply },
  ]);

  applyConversationFrame(feed, itemFrame("26", {
    kind: "tool", position: "6", settled: false, tool: { ...tool, id: "retry", retryOf: tool.id },
  }));
  expect(selectConversationTimeline(feed)[1]).toEqual({
    kind: "tools", tools: [{ ...tool, status: "failed" }],
  });
});

test("new tools remain visible while waiting for their reply", () => {
  const feed = createConversationFeed();
  const tool: ToolProgress = { id: "attempt", name: "scheduled_tasks", status: "running" };
  applyConversationFrame(feed, messageFrame("21", "5", reply));
  applyConversationFrame(feed, itemFrame("23", { kind: "tool", position: "6", settled: false, tool }));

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
    : String(url).endsWith("/health") ? Response.json({ service, protocolVersion: protocol.version })
    : sse(++streams === 1
      ? alert("100", "background_result") + event(bot.id, user) + marker + liveAlert
      : event(bot.id, user) + event(bot.id, reply) + alert("121", "actionable_failure")
        + marker + liveAlert + alert("121", "actionable_failure")
        + alert("122", "background_result") + event("another-bot", report))) as typeof fetch);
  const deliveries: [id: string, phase: string][] = [];
  const notifications: DeviceNotification[] = [];

  try {
    const shell = globalThis.__METHEUS_SHELL__;
    const pair = async (origin: string, code: string) => {
      expect(origin).toBe(otherUrl);
      expect(code).toBe("pairing-code");
      throw { code: "protocol_version_mismatch", baseUrl: origin, protocolVersion: 0 };
    };
    globalThis.__METHEUS_SHELL__ = { ...shell, service: { ...shell.service, pair } };
    await pairService({ serviceUrl: otherUrl, code: " pairing-code " });
    expect(connectionState()).toMatchObject({ paired: true, pending: false, serviceUrl: baseUrl });
    expect(connectionState().message).toContain("different protocol versions");
    expect(fetcher).not.toHaveBeenCalled();
    globalThis.__METHEUS_SHELL__ = shell;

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
      [`${baseUrl}/bots`, "Bearer fixture-pairing", null, String(protocol.version)],
      [`${otherUrl}/health`, null, null, null],
      [`${baseUrl}/bots`, "Bearer fixture-pairing", null, String(protocol.version)],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "0", String(protocol.version)],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", "5", String(protocol.version)],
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
  { name: "previous-version remote on first stream connection", local: false, reconnect: false, health: { protocolVersion: 2 }, version: 2, guidance: "on the host" },
  { name: "version-0 local on first stream connection", local: true, reconnect: false, health: {}, version: 0, guidance: "Stop the running Agent Daemon" },
  { name: "newer daemon on reconnect", local: false, reconnect: true, health: { protocolVersion: 4 }, version: 4, guidance: "Check for updates" },
])("$name blocks the desktop", async ({ local, reconnect, health, version, guidance }) => {
  const baseUrl = local ? "http://127.0.0.1:8765" : "https://daemon.example";
  const daemon = { baseUrl: "http://127.0.0.1:8765", paired: local, autostart: true } as Shell["agentDaemon"];
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = { protocol, service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing" } } as Shell;
  const fetcher = spyOn(globalThis, "fetch");
  if (reconnect) {
    fetcher.mockResolvedValueOnce(Response.json({ service, protocolVersion: protocol.version }))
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
    expect(html).toContain(`>Protocol ${protocol.version}<`);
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

  reconcileConversationSnapshot(openedLater, messageSnapshot([user, reply]));
  applyConversationFrame(openedLater, messageFrame("21", "2", reply));
  receiveSharedMessage(feeds, { botId: bot.id, message: reply });
  expect(selectOrderedMessages(openedLater)).toEqual([user, reply]);
});

test("paired desktop catches up on other Bots and keeps terminal requests closed", async () => {
  const controller = new AbortController();
  const baseUrl = "https://daemon.example";
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol,
    service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing" },
  } as Shell;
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
  const credentialFrame = (id: string, request: CredentialRequest) => itemFrame(id, {
    kind: "credential_request", position: "7", settled: request.status !== "pending", credentialRequest: request,
  });
  applyConversationFrame(conversationFeed(feeds, replayed.bot), credentialFrame("14", replayed));
  const notifications: DeviceNotification[] = [];
  const snapshotStarted = Promise.withResolvers<void>();
  const terminalsReceived = Promise.withResolvers<void>();
  let attention: ReadonlyMap<string, CredentialRequest> = new Map();
  const reconnected = Promise.withResolvers<void>();
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, options) => {
    const headers = new Headers(options?.headers);
    if (url === `${baseUrl}/health`) {
      expect(headers.has("Authorization")).toBe(false);
      return Response.json({ service, protocolVersion: protocol.version });
    }
    expect(headers.get("Authorization")).toBe("Bearer fixture-pairing");
    expect(headers.get(protocol.header)).toBe(String(protocol.version));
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
    applyConversationFrame(feed, credentialFrame("81", pending));
    applyConversationFrame(feed, credentialFrame("82", pending));
    expect(selectConversationTimeline(feed)).toEqual([{ kind: "credential_request", request: pending }]);
    for (const terminal of terminals) {
      const feed = conversationFeed(feeds, terminal.bot);
      applyConversationFrame(feed, credentialFrame("90", { ...terminal, status: "pending" }));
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

test("synced user attachments show up to three image tiles and count the dimmed tile in overflow", () => {
  const images = ["one", "two", "three", "four", "five"].map(id => ({
    id, name: `${id}.png`, mediaType: "image/png", available: id !== "three",
  }));
  const notes = { id: "notes", name: "notes.txt", mediaType: "text/plain", available: true };

  for (const [count, expected] of [
    [3, ["View one.png", "View two.png", "View three.png, content unavailable"]],
    [5, ["View one.png", "View two.png", "View three.png and 2 more images, content unavailable"]],
  ] as const) {
    const feed = createConversationFeed();
    const message = { ...user, attachments: [notes, ...images.slice(0, count)] };
    reconcileConversationSnapshot(feed, messageSnapshot([message]));
    const html = renderToStaticMarkup(createElement(AgentMessageAttachments, {
      botId: bot.id,
      message: selectOrderedMessages(feed)[0]!,
      connected: true,
      reuseDisabled: false,
      onReuse: () => {},
    }));

    expect([...html.matchAll(/aria-label="(View [^"]+\.png[^"]*)"/g)].map(match => match[1])).toEqual([...expected]);
    expect(html.match(/>\+\d+</g) ?? []).toEqual(count === 5 ? [">+3<"] : []);
    if (count === 5) expect(html).toMatch(/>\+3<\/span><span[^>]*>Content unavailable<\/span>/);
    expect(html).toContain('aria-label="View notes.txt"');
    expect(html).toContain('aria-label="Reuse notes.txt"');
  }
});

function renderSyncedReply(text: string, attachments: NonNullable<AgentMessage["attachments"]> = []) {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([{ ...reply, text, attachments }]));
  return renderToStaticMarkup(createElement(ConversationMessage, {
    message: selectOrderedMessages(feed)[0]!,
    attachmentContext: { botId: bot.id, connected: true, reuseDisabled: false, onReuse: () => {} },
  }));
}

const workspaceImages = ["chart", "graph"].map(id => ({
  id, name: `${id}.png`, mediaType: "image/png", available: true,
}));

test("synced Bot replies move Markdown images below the text in order and show each URL once", () => {
  const html = renderSyncedReply([
    "Before [![First][first]](https://ci.example/run/42), between ![Second](https://[fd1::1]/second.png), after.",
    "",
    "- ![Duplicate](https://images.example/first.png)",
    "",
    "## ![Duplicate heading](https://images.example/first.png)",
    "",
    "[first]: https://images.example/first.png",
  ].join("\n"), workspaceImages);

  expect([...html.matchAll(/aria-label="(View [^"]+)"/g)].map(match => match[1])).toEqual([
    "View First", "View Second", "View chart.png and 1 more image",
  ]);
  expect(html).toContain('Before <a href="https://ci.example/run/42">First</a>, between , after.</p>');
  expect(html).not.toContain("Duplicate");
  expect(html).not.toMatch(/<(li|ul|h2)\b/);
  const images = [...html.matchAll(/<img\b[^>]*>/g)].map(([image]) => image);
  expect(images.map(image => image.match(/\bsrc="([^"]+)"/)?.[1])).toEqual([
    "https://images.example/first.png",
    "https://[fd1::1]/second.png",
  ]);
  for (const image of images) {
    expect(image.toLowerCase()).toContain('referrerpolicy="no-referrer"');
    expect(html.indexOf(image)).toBeGreaterThan(html.indexOf("after."));
  }
});

test("Bot reply images with refused destinations render as links", () => {
  const destinations = [
    "https://localhost./image.png",
    "https://preview.localhost/image.png",
    "https://printer.LOCAL./image.png",
    "https://0x7f000001/image.png",
    "https://0.0.0.0/image.png",
    "https://10.0.0.1/image.png",
    "https://172.31.0.1/image.png",
    "https://192.168.0.1/image.png",
    "https://169.254.0.1/image.png",
    "https://[::1]/image.png",
    "https://[fd00::1]/image.png",
    "https://[febf::1]/image.png",
    "https://[::ffff:192.168.0.1]/image.png",
    "https://[::127.0.0.1]/image.png",
    "http://images.example/image.png",
  ];
  const html = renderSyncedReply(destinations.map((url, index) => index === 0
    ? `[Documentation ![Local image](${url})](https://docs.example/)`
    : `![Local image](${url})`,
  ).join("\n\n"));

  expect(html).not.toContain("<img");
  expect(html).toMatch(/<a href="https:\/\/docs\.example\/">Documentation\s*<\/a>/);
  expect([...html.matchAll(/<a href="([^"]+)">Local image<\/a>/g)].map(match => match[1])).toEqual(destinations);
});

test("Bot replies reserve room for Workspace attachments within twenty images", () => {
  const images = Array.from({ length: 21 }, (_, index) =>
    `![Image ${index + 1}](https://images.example/${index + 1}.png)`,
  );
  const html = renderSyncedReply([...images, "![Duplicate overflow](https://images.example/19.png)"].join("\n\n"), workspaceImages);

  expect(html).toContain('aria-label="View Image 3 and 17 more images"');
  expect(html).not.toContain('<a href="https://images.example/18.png">');
  expect(html).toContain('<a href="https://images.example/19.png">Image 19</a>');
  expect(html).toContain('<a href="https://images.example/21.png">Image 21</a>');
  expect(html).toContain('<a href="https://images.example/19.png">Duplicate overflow</a>');
});

test("an image-only Bot reply recovered by Conversation Sync shows the Workspace images in call order", () => {
  const html = renderSyncedReply("", workspaceImages);
  expect([...html.matchAll(/aria-label="(View [^"]+)"/g)].map(match => match[1])).toEqual([
    "View chart.png", "View graph.png",
  ]);
});
