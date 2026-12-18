import { expect, spyOn, test } from "bun:test";
import { ActionMessageSchema } from "@a2ui/web_core/v1_0";
import { InfiniteQueryObserver, QueryClient, QueryClientProvider, QueryObserver } from "@tanstack/react-query";
import { Window } from "happy-dom";
import { act, createElement, Fragment, useLayoutEffect, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import botCardVectors from "../../agent-daemon/tests/fixtures/bot-cards.json";
import functionVectors from "../../agent-daemon/tests/fixtures/bot-card-functions.json";
import renderError from "../../agent-daemon/tests/fixtures/bot-card-error.json";
import renameProject from "../../agent-daemon/tests/fixtures/bot-card-action.json";
import extension from "../../../crates/daemon-core/src/cards/metheus-v1.json";
import stagedSurface from "../../agent-daemon/tests/fixtures/bot-card-surface.json";
import { MessageScrollerContent, MessageScrollerProvider, MessageScrollerViewport } from "../src/components/ui/message-scroller.tsx";
import { AgentConversationView, BotQuestionCard, ConversationMessage, ConversationRows } from "../src/components/AgentConversation.tsx";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { agentDaemon, DaemonError, followConversation, followConversationSync, type AgentBot, type AgentMessage, type AgentWork, type CardResponse, type CardResponseRequest, type ConversationFrame, type ConversationItem, type ConversationSnapshot, type ConversationTimelinePage, type DeviceNotification, type BotCardPart, type BotQuestion, type WireConversationSnapshot } from "../src/lib/agentDaemon.ts";
import { AgentMessageAttachments } from "../src/components/AgentMessageAttachments.tsx";
import { BotCard } from "../src/components/BotCard.tsx";
import { MotionProvider } from "../src/lib/MotionProvider.tsx";
import { setMotion } from "../src/lib/appUiStore.ts";
import { removeCardDrafts } from "../src/lib/botCardDrafts.ts";
import { isInteractiveCard } from "../src/lib/botCardGraph.ts";
import { syncConversations } from "../src/lib/conversationSync.ts";
import {
  applyConversationFrame,
  createConversationFeed,
  conversationFeed,
  loadEarlierTimelinePage,
  receiveCredentialRequest,
  reconcileConversationSnapshot,
  selectConversationTimeline,
  selectOrderedMessages,
  submitCardResponse,
  useConversationSession,
  type ConversationFeed,
  type ConversationTransport,
} from "../src/lib/conversationSession.ts";
import type { CredentialRequest } from "../src/lib/credentialRequests.ts";
import { clearProtocolMismatch, daemonHealthProtocol, probeDaemonProtocol, protocolMismatch, recordDaemonHealthProtocol } from "../src/lib/daemonProtocol.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { enProblemControls, enProblems } from "../src/lib/i18n/problems/en.ts";
import { problemCatalogs, problemControls } from "../src/lib/problems.ts";
import { connectionState, disconnectService, initializeConnection, pairService } from "../src/lib/pairing.ts";
import { daemonBootstrap } from "../src/lib/daemonIpc.ts";
import { daemonQueries, refreshBotLibraries, retainBotLibraries } from "../src/lib/daemonQueries.ts";
import type { LocalDaemonInfo } from "../src/lib/generated/bindings.ts";
import { metheusAvatar } from "./helpers/bot-avatar.ts";
import { conversationSnapshot } from "./helpers/conversation-snapshot-wire.ts";
import { deferredResponse } from "./helpers/deferred-response.ts";
import { scrollGeometry } from "./helpers/scroll-geometry.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";
import { fixtureDaemonInstanceId } from "./helpers/native-defaults.ts";
import { TimelineCache, type CachedConversationTimeline } from "../src/lib/timelineCache.ts";
import { memoryTimelineCacheStore } from "./helpers/memoryTimelineCache.ts";

const daemonScope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };

const protocol = { version: 10, minDaemonVersion: 10 };
const service = "metheus-agent-daemon";
const daemonHealth = { service, protocolVersion: protocol.version, instanceId: fixtureDaemonInstanceId };
const bot: AgentBot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
const user: AgentMessage = { id: 5, role: "user", text: "Check the draft." };
const reply: AgentMessage = { id: 9, role: "assistant", text: "The draft reads well." };

const card = {
  kind: "question", blocking: true,
  id: "00000000-0000-4000-8000-000000000001",
  question: {
    id: "tone", prompt: "Which tone should I use?", kind: "single", required: true,
    options: [{ id: "formal", label: "Formal" }, { id: "casual", label: "Casual" }],
  },
} satisfies BotQuestion;
const question: AgentMessage = { id: 10, role: "assistant", text: "", cards: [card] };
const selection = {
  card: { messageId: question.id, cardId: card.id },
  selection: { questionId: "tone", optionId: "formal" },
};
const answer: AgentMessage = { id: 11, role: "user", text: "Internal Card Response representation" };
const confirmation = {
  id: 11,
  cardResponse: { ...selection, enteredValues: {}, botAuthored: { prompt: card.question.prompt, optionLabel: "Formal" } },
};
const plain: AgentMessage = { id: 12, role: "user", text: "Actually, just check the spelling." };

function answeredItem(status = "completed", message = question, receipt: { id: number; cardResponse: CardResponse } = confirmation) {
  return {
    kind: "message", message, position: "1", settled: status === "completed",
    cardStates: [{ cardId: receipt.cardResponse.card.cardId, outcome: receipt.cardResponse, work: { messageId: receipt.id, status } }],
  } satisfies ConversationItem;
}

function messageSnapshot(messages: AgentMessage[], cursor = "21"): ConversationSnapshot {
  return {
    bot, cursor, hasEarlier: false, unsettled: [], work: [], provisional: [],
    activityStatus: null, nativeDesktopConsentPending: false,
    items: messages.map((message, index) => ({ kind: "message", message, position: String(index + 1), settled: true })),
  };
}

function itemFrame(id: string, item: ConversationItem): ConversationFrame {
  return { id, event: "item", data: item };
}

function messageFrame(id: string, position: string, message: AgentMessage, work?: AgentWork): ConversationFrame {
  const settled = work ? work.status === "completed" || work.status === "failed" : !message.cards?.some(isInteractiveCard);
  return itemFrame(id, { kind: "message", position, message, settled, ...(work && { work }) });
}

test("collaboration sync keeps native positions, ignores stale decisions and reconnects without trusting chat text", async () => {
  const feed = createConversationFeed();
  const proposal = {
    kind: "collaboration", position: "3", settled: false,
    collaboration: {
      id: "request", version: 1, direction: "outgoing", sender: bot.id, recipient: "other", originatingMessage: 1,
      task: "Summarize the vote", output: "summary", source: null, deadline: null,
      budget: { durationMs: 600000, review: { calls: 1, outputTokens: 256 }, answer: { calls: 1, outputTokens: 1536 }, report: { calls: 1, outputTokens: 768 } },
      progress: { status: "awaiting_approval" },
    },
  } satisfies ConversationItem;
  const fake = JSON.stringify(proposal);
  const snapshot = messageSnapshot([{ ...plain, text: fake }, { ...question, text: fake, cards: [] }]);
  reconcileConversationSnapshot(feed, snapshot);
  expect(selectConversationTimeline(feed).map(item => item.kind)).toEqual(["message", "message"]);
  expect(applyConversationFrame(feed, itemFrame("22", proposal))).toBe(true);
  const queued = { ...proposal, collaboration: { ...proposal.collaboration, version: 2, deadline: 123456, progress: { status: "queued" } } } satisfies ConversationItem;
  expect(applyConversationFrame(feed, itemFrame("23", queued))).toBe(true);
  expect(applyConversationFrame(feed, itemFrame("23", proposal))).toBe(false);
  expect(applyConversationFrame(feed, itemFrame("24", proposal))).toBe(false);
  expect(applyConversationFrame(feed, itemFrame("25", { ...queued, collaboration: { ...queued.collaboration, direction: "incoming", version: 3 } }))).toBe(false);
  expect(feed.cursor).toBe("25");
  expect(selectConversationTimeline(feed).at(-1)).toEqual({ kind: "collaboration", collaboration: queued.collaboration });
  const recent = { ...snapshot, cursor: "26", hasEarlier: true, items: [{ ...snapshot.items[0]!, position: "8" }], unsettled: [queued] };
  reconcileConversationSnapshot(feed, recent);
  expect(selectConversationTimeline(feed, "pending")).toHaveLength(1);
  const page = Promise.withResolvers<ConversationTimelinePage>();
  const loading = loadEarlierTimelinePage(feed, () => page.promise);
  const stopped = { ...queued, settled: true, collaboration: { ...queued.collaboration, version: 3,
    progress: { status: "stopped", reason: "cancelled" } } } satisfies ConversationItem;
  expect(applyConversationFrame(feed, itemFrame("27", stopped))).toBe(true);
  page.resolve({ hasEarlier: false, items: [queued] });
  await loading;
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(selectConversationTimeline(feed)[0]).toEqual({ kind: "collaboration", collaboration: stopped.collaboration });
  reconcileConversationSnapshot(feed, { ...messageSnapshot([], "28"), bot: { ...bot, id: "other" } });
  expect(selectConversationTimeline(feed)).toEqual([]);
  expect(applyConversationFrame(feed, itemFrame("29", proposal))).toBe(false);
});

function deliveredItem(direction: "incoming" | "outgoing") {
  const recipient = direction === "incoming" ? bot.id : "other";
  return {
    kind: "collaboration", position: "3", settled: true, collaboration: {
      id: "request", version: 8, direction, sender: direction === "outgoing" ? bot.id : "other",
      recipient, originatingMessage: 1, task: "Compare", output: "summary",
      source: { title: "Private title", documentId: "doc", documentRevision: 1 }, deadline: 123456,
      budget: { durationMs: 600000, review: { calls: 1, outputTokens: 256 }, answer: { calls: 1, outputTokens: 1536 }, report: { calls: 1, outputTokens: 768 } },
      progress: { status: "completed", text: "Approved", citations: [{
        botId: recipient, documentId: "doc", documentRevision: 1, afterUtf16: 8, title: "Private title",
        locator: { chunkIndex: 0, sectionPath: null, pageNumber: null, slideNumber: null, sheet: null, rowStart: null, rowEnd: null, cellRange: null },
      }], extraction_methods: ["vlm"], report: { status: "reported" } },
    },
  } satisfies ConversationItem;
}

test("collaboration sync rejects invalid live provenance before it can displace a valid card", () => {
  for (const methods of [undefined, [], [""], ["parser", "vlm"], ["unsupported"]]) {
    const delivered = deliveredItem("incoming");
    const invalid = JSON.parse(JSON.stringify(delivered));
    invalid.collaboration.progress.extraction_methods = methods;
    const feed = createConversationFeed();
    reconcileConversationSnapshot(feed, messageSnapshot([]));
    expect(applyConversationFrame(feed, itemFrame("22", invalid))).toBe(false);
    expect(selectConversationTimeline(feed)).toEqual([]);
    expect(applyConversationFrame(feed, itemFrame("23", delivered))).toBe(true);
  }
});

test("collaboration revocation outside loaded history wins over stale updates across page boundaries on both sides", async () => {
  for (const direction of ["incoming", "outgoing"] as const) {
    const feed = createConversationFeed();
    const recent = { ...messageSnapshot([]), hasEarlier: true, items: [timelineMessage(9)] };
    reconcileConversationSnapshot(feed, recent);
    const delivered = deliveredItem(direction);
    const removed = { ...delivered, collaboration: { ...delivered.collaboration, source: null, referencesUnavailable: true, version: 9,
      progress: { ...delivered.collaboration.progress, citations: [] } } };
    const gap = Promise.withResolvers<ConversationTimelinePage>();
    const loading = loadEarlierTimelinePage(feed, () => gap.promise);
    applyConversationFrame(feed, itemFrame("22", removed));
    gap.resolve({ items: [timelineMessage(7)], hasEarlier: true });
    await loading;
    expect(selectConversationTimeline(feed, "pending")).toEqual([]);
    expect(selectConversationTimeline(feed)).toHaveLength(2);
    applyConversationFrame(feed, itemFrame("23", delivered));
    await loadEarlierTimelinePage(feed, async () => ({ items: [delivered], hasEarlier: false }));
    expect(selectConversationTimeline(feed)[0]).toEqual({ kind: "collaboration", collaboration: removed.collaboration });
  }
});

test("discovery redactions before and during paging remove only retired links and survive reconnect", async () => {
  const feed = createConversationFeed();
  const gone = { id: "gone", botId: "removed", botName: "Past", messageId: 5 };
  const kept = { id: "current", botId: "active", botName: "Present", messageId: 8 };
  const reply: AgentMessage = { id: 3, role: "assistant", text: "Two results." };
  const previous = { ...reply, sourceLinks: [gone, kept] };
  const current = { ...reply, sourceLinks: [kept] };
  const recent = { ...messageSnapshot([]), hasEarlier: true, items: [timelineMessage(9)] };
  reconcileConversationSnapshot(feed, recent);
  applyConversationFrame(feed, messageFrame("24", "3", current));
  applyConversationFrame(feed, messageFrame("23", "3", previous));
  const stale = { items: [{ ...timelineMessage(3), message: previous }], hasEarlier: false };
  await loadEarlierTimelinePage(feed, async () => stale);
  expect(selectConversationTimeline(feed)[0]).toEqual({ kind: "message", message: current });
  reconcileConversationSnapshot(feed, { ...recent, cursor: "25" });
  const page = Promise.withResolvers<ConversationTimelinePage>();
  const loading = loadEarlierTimelinePage(feed, () => page.promise);
  applyConversationFrame(feed, messageFrame("26", "3", reply));
  page.resolve(stale);
  await loading;
  expect(selectConversationTimeline(feed)[0]).toEqual({ kind: "message", message: reply });
  reconcileConversationSnapshot(feed, messageSnapshot([reply], "27"));
  applyConversationFrame(feed, messageFrame("26", "1", previous));
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "message", message: reply }]);
});

function inLanguage(content: ReactNode, language: string) {
  return createElement(DisplayLanguageProvider, { preferredLanguages: [language], children: content });
}

function inEnglish(content: ReactNode) {
  return inLanguage(content, "en");
}

function conversationMarkup(feed: ConversationFeed, language = "en") {
  return renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: [language], children: createElement(QueryClientProvider, {
      client: new QueryClient(), children: createElement(AgentConversationView, { scope: daemonScope,
        bot, feed, onMissing: () => {}, onScheduledTasksChanged: () => {}, target: undefined,
      }),
    }),
  }));
}

test.each([
  ["en", "Working…"], ["zh-Hans", "处理中…"], ["zh-Hant", "處理中…"], ["ja", "処理中…"],
] as const)("eligible queued work shows the Activity Status fallback in %s", (locale, label) => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, {
    ...messageSnapshot([user]), work: [{ messageId: user.id, status: "queued" }],
  });
  const markup = conversationMarkup(feed, locale);
  expect(markup).toContain(label);
  expect(markup).toContain("motion-full:shimmer");
  applyConversationFrame(feed, messageFrame("22", "1", user, {
    messageId: user.id, status: "queued", reason: "provider_unconfigured",
  }));
  const blocked = conversationMarkup(feed, locale);
  expect(blocked).not.toContain(label);
  expect(blocked).not.toContain("data-part=");
});

test("Activity Status restores a kind, prefers purpose and handles turn-addressed clears", () => {
  const feed = createConversationFeed();
  const turnId = "current";
  reconcileConversationSnapshot(feed, {
    ...messageSnapshot([user]), work: [{ messageId: user.id, status: "running" }],
    activityStep: { turnId, kind: "using_app", app: "Calendar" },
  });
  expect(conversationMarkup(feed)).toContain("Using Calendar…");
  applyConversationFrame(feed, { event: "activity_status", data: { turnId, kind: "searching", text: "Finding a train" } });
  expect(conversationMarkup(feed, "ja")).toContain("Finding a train");
  applyConversationFrame(feed, { event: "activity_status", data: { turnId, kind: "using_app", text: null } });
  applyConversationFrame(feed, { event: "activity_status", data: { turnId: "previous", text: null } });
  expect(conversationMarkup(feed)).toContain("Using an app…");
  const future = JSON.parse('{"turnId":"current","kind":"future_kind","text":null}');
  applyConversationFrame(feed, { event: "activity_status", data: future });
  expect(conversationMarkup(feed)).toContain("Working…");
  applyConversationFrame(feed, { event: "activity_status", data: { ...future, text: "Checking the timetable" } });
  expect(conversationMarkup(feed)).toContain("Checking the timetable");
  applyConversationFrame(feed, { event: "activity_status", data: { turnId, text: null } });
  expect(conversationMarkup(feed)).toContain("Working…");
});

test("a legacy Conversation Snapshot shows only committed messages", () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, conversationSnapshot);
  const markup = conversationMarkup(feed);
  expect(markup).toContain("One question");
  expect(markup).not.toContain("Draft reply");
});

test("an empty Conversation moves from loading to the start prompt even with a legacy draft", () => {
  const feed = createConversationFeed();
  expect(conversationMarkup(feed)).toContain("Loading Conversation…");
  reconcileConversationSnapshot(feed, { ...messageSnapshot([]), provisional: conversationSnapshot.provisional });
  const markup = conversationMarkup(feed);
  expect(markup).toContain("Start a Conversation with Proofreader");
  expect(markup).not.toContain("Loading Conversation…");
  expect(markup).not.toContain("Draft reply");
});

test("Activity Status hides during each kind of user input and restores the waiting phrase", () => {
  const feed = createConversationFeed();
  const activityStatus = { turnId: "root-turn", text: "Checking the report totals" };
  reconcileConversationSnapshot(feed, {
    ...messageSnapshot([user]), activityStatus, nativeDesktopConsentPending: true,
    provisional: [{ turnId: activityStatus.turnId, segment: 0, text: "A provisional reply" }],
    work: [{ messageId: user.id, status: "waiting" }],
  });
  const phrase = activityStatus.text;
  const awaitingConsent = conversationMarkup(feed);
  expect(awaitingConsent).not.toContain(phrase);
  expect(awaitingConsent).not.toContain("data-part=");
  applyConversationFrame(feed, { event: "native_desktop_consent", data: false });
  const visible = conversationMarkup(feed);
  expect(visible.match(/Checking the report totals/g)).toHaveLength(1);
  expect(visible).not.toContain("A provisional reply");
  expect(visible).toContain('data-slot="marker-icon"');
  expect(visible).toContain("data-part=");

  const approval = {
    id: "approve-write", bot: bot.id, botName: bot.name, tool: "write", target: "Workspace",
    operation: "Save report", status: "pending", reason: "Requires approval.",
  } as const;
  applyConversationFrame(feed, itemFrame("22", { kind: "approval", position: "2", settled: false, approval }));
  expect(conversationMarkup(feed)).not.toContain(phrase);
  applyConversationFrame(feed, itemFrame("23", {
    kind: "approval", position: "2", settled: true, approval: { ...approval, status: "allowed" },
  }));
  expect(conversationMarkup(feed)).toContain(phrase);

  const request: CredentialRequest = {
    id: "capture", bot: bot.id, status: "pending", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  };
  applyConversationFrame(feed, itemFrame("24", {
    kind: "credential_request", position: "3", settled: false, credentialRequest: request,
  }));
  expect(conversationMarkup(feed)).not.toContain(phrase);
  applyConversationFrame(feed, itemFrame("25", {
    kind: "credential_request", position: "3", settled: true, credentialRequest: { ...request, status: "declined" },
  }));
  expect(conversationMarkup(feed)).toContain(phrase);
  expect(feed.activityStatus).toEqual(activityStatus);

  applyConversationFrame(feed, messageFrame("26", "1", user, { messageId: user.id, status: "completed" }));
  applyConversationFrame(feed, { event: "activity_status", data: { turnId: activityStatus.turnId, text: null } });
  expect(conversationMarkup(feed)).not.toContain(phrase);
  expect(conversationMarkup(feed)).not.toContain("Working…");
  expect(feed.activityStatus).toBeNull();
});

test.each([
  ["interrupted", { code: "turn_daemon_interrupted", message: "Operator diagnostic" }],
  ["failed", { code: "turn_provider_rate_limited", message: "Operator diagnostic" }],
  ["failed", { code: "turn_stream_truncated", message: "Operator diagnostic" }],
] as const)("a Turn with %s work renders the same retry notice live, after reopening, and on an older page", async (status, problem) => {
  const feed = createConversationFeed();
  const explanation = enProblems[problem.code];
  const browser = new Window();
  const failed: ConversationItem = {
    kind: "message", position: "1", settled: status === "failed", message: user,
    work: { messageId: user.id, status, problem },
  };
  const assertNotice = () => {
    browser.document.body.innerHTML = conversationMarkup(feed);
    const notice = [...browser.document.querySelectorAll('[role="alert"]')].find(alert => alert.textContent?.includes(explanation));
    expect(notice).toBeDefined();
    expect(notice?.querySelector("button")?.textContent).toBe(enProblemControls.retry);
    expect(browser.document.body.textContent).not.toContain(problem.message);
  };

  applyConversationFrame(feed, { id: "19", event: "error", data: { ...problem, turnId: "first", messageId: user.id } });
  expect(feed.cursor).toBe("19");
  assertNotice();
  applyConversationFrame(feed, itemFrame("20", failed));
  assertNotice();
  expect(browser.document.querySelectorAll('[role="alert"]')).toHaveLength(1);
  applyConversationFrame(feed, messageFrame("21", "1", user, { messageId: user.id, status: "queued" }));
  expect(conversationMarkup(feed)).not.toContain(explanation);

  reconcileConversationSnapshot(feed, { ...messageSnapshot([]), items: [failed] });
  assertNotice();

  const latest = messageSnapshot([reply]);
  latest.items[0]!.position = "2";
  reconcileConversationSnapshot(feed, { ...latest, hasEarlier: true });
  expect(conversationMarkup(feed)).not.toContain(explanation);
  await loadEarlierTimelinePage(feed, async () => ({ items: [failed], hasEarlier: false }));
  assertNotice();
});

test("a future Turn error stays readable when live and persisted Work reports it", () => {
  const feed = createConversationFeed();
  const problem = { code: "future_turn_failure", message: "English diagnostic from a newer daemon" };
  const text = "The Agent Daemon reported an error.";
  const assertNotice = () => {
    const markup = conversationMarkup(feed);
    expect(markup.match(/The Agent Daemon reported an error\./g)).toHaveLength(1);
    expect(markup).not.toContain(problem.message);
    expect(markup).not.toContain(`>${enProblemControls.retry}</button>`);
  };

  reconcileConversationSnapshot(feed, messageSnapshot([user]));
  applyConversationFrame(feed, { id: "22", event: "error", data: { ...problem, turnId: "future", messageId: user.id } });
  assertNotice();
  expect(feed.cursor).toBe("22");

  const work: AgentWork = { messageId: user.id, status: "failed", problem: problem as AgentWork["problem"] & object };
  applyConversationFrame(feed, messageFrame("23", "1", user, work));
  assertNotice();
  reconcileConversationSnapshot(feed, { ...messageSnapshot([user], "23"), work: [work] });
  assertNotice();
  applyConversationFrame(feed, { event: "error", data: { code: "shell_connection_changed", message: problem.message } });
  expect(feed.error).toBeUndefined();
  expect(conversationMarkup(feed)).toContain(text);
});

test("a live Turn write failure remains visible after reconnecting", async () => {
  const feed = createConversationFeed();
  const snapshot = messageSnapshot([user]);
  reconcileConversationSnapshot(feed, {
    ...snapshot, provisional: [{ turnId: "unsaved", segment: 0, text: "Partial reply" }],
  });
  const restoreNative = installNativeFixture({
    protocol, baseUrl: "https://daemon.example",
  });
  const event = { turnId: "unsaved", code: "turn_result_unsaved", message: "Operator diagnostic" };
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(
    `event: error\ndata: ${JSON.stringify(event)}\n\n`,
    { headers: { "content-type": "text/event-stream" } },
  ));
  try {
    await followConversation(bot.id, feed.cursor, new AbortController().signal, () => {}, frame => applyConversationFrame(feed, frame), daemonScope);
    expect(conversationMarkup(feed)).not.toContain("Partial reply");
    expect(feed.cursor).toBe(snapshot.cursor);
    reconcileConversationSnapshot(feed, snapshot);
    const markup = conversationMarkup(feed);
    expect(markup).toContain(enProblems.turn_result_unsaved);
    expect(markup).not.toContain(event.message);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test.each(["en", "zh-Hans", "zh-Hant", "ja"] as const)("authentication and unconfigured work offer localized settings in %s", locale => {
  const feed = createConversationFeed();
  const problem = { code: "turn_provider_authentication_failed", message: "Operator diagnostic" } as const;
  const browser = new Window();
  function assertNotice(code: "turn_provider_authentication_failed" | "provider_unconfigured", retry: boolean) {
    browser.document.body.innerHTML = conversationMarkup(feed, locale);
    const alert = browser.document.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain(problemCatalogs[locale][code]);
    expect(alert?.querySelector('a[href="#/settings/providers"]')?.textContent).toBe(problemControls[locale].openProviders);
    expect(alert?.querySelector("button")?.textContent).toBe(retry ? problemControls[locale].retry : undefined);
  }
  applyConversationFrame(feed, { id: "19", event: "error", data: { ...problem, turnId: "first", messageId: user.id } });
  assertNotice(problem.code, true);
  applyConversationFrame(feed, messageFrame("20", "1", user, { messageId: user.id, status: "failed", problem }));
  assertNotice(problem.code, true);
  applyConversationFrame(feed, messageFrame("21", "1", user, { messageId: user.id, status: "queued", reason: "provider_unconfigured" }));
  assertNotice("provider_unconfigured", false);
});

test.each([
  ["queued", undefined], ["waiting", undefined], ["failed", undefined],
  ["failed", "turn_context_after_tools"], ["interrupted", "turn_context_retryable"],
  ["failed", "turn_bot_failed"], ["failed", "turn_empty_model_reply"], ["failed", "tool_subagent_failed"], ["failed", "request_invalid"],
] as const)("hides a notice for %s work with %s", (status, code) => {
  const feed = createConversationFeed();
  const problem = code && { code, message: "Operator diagnostic" };
  applyConversationFrame(feed, messageFrame("20", "1", user, { messageId: user.id, status, ...(problem && { problem }) }));
  applyConversationFrame(feed, { id: "21", event: "error", data: { code: code ?? "turn_failed", message: "Operator diagnostic", turnId: "old" } });
  const markup = conversationMarkup(feed);
  expect(markup).toContain(user.text);
  expect(markup).not.toContain('role="alert"');
  expect(markup).not.toContain("Operator diagnostic");
});

test("a Bot Question selection is confirmed only on the original card", () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, { ...messageSnapshot([]), items: [answeredItem()] });
  const markup = conversationMarkup(feed);
  expect(selectOrderedMessages(feed)).toEqual([question]);
  expect(selectConversationTimeline(feed)).toHaveLength(1);
  expect(markup.match(/>Formal</g)).toHaveLength(1);
  expect(markup).not.toContain('aria-label="User message"');
});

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
  applyConversationFrame(feed, itemFrame("22", answeredItem("queued")));
  applyConversationFrame(feed, itemFrame("23", answeredItem("interrupted")));
  const answered = conversationMarkup(feed);
  expect(answered.match(/>Formal</g)).toHaveLength(1);
  expect(answered.match(/aria-label="User message"/g)).toHaveLength(1);
  expect(answered).not.toContain("Casual");
  expect(feed.work.get(confirmation.id)?.status).toBe("interrupted");
  expect(answered).toContain(enProblemControls.retry);
  expect(answered).toContain(enProblems.turn_daemon_interrupted);
});

test.each(["before", "after"])("a per-Bot Card Response item reconciles a submission %s its acknowledgment fails", async order => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const receipt = Promise.withResolvers<AgentMessage>();
  const submitting = submitCardResponse(feed, selection, () => receipt.promise);
  const deliver = () => applyConversationFrame(feed, itemFrame("22", answeredItem()));

  if (order === "before") deliver();
  receipt.reject(new TypeError("Connection lost"));
  await submitting;
  if (order === "after") deliver();

  expect(feed.cardSubmissions.size).toBe(0);
  expect(feed.failure).toBe("");
  expect(selectOrderedMessages(feed)).toEqual([question]);
  const rendered = conversationMarkup(feed);
  expect(rendered).toContain(">Formal<");
  expect(rendered).not.toContain("Skipped");
  expect(rendered).not.toContain('aria-label="User message"');
});

test("a late question receipt preserves the interrupted work on an earlier card", async () => {
  const feed = createConversationFeed();
  const followUp = { ...reply, id: 12 };
  const snapshot = messageSnapshot([followUp]);
  snapshot.items[0]!.position = "2";
  const older = { kind: "message", message: question, position: "1", settled: false } as const;
  reconcileConversationSnapshot(feed, { ...snapshot, hasEarlier: true, unsettled: [older] });
  const receipt = Promise.withResolvers<typeof confirmation>();
  const submitting = submitCardResponse(feed, selection, () => receipt.promise);
  expect(feed.cardSubmissions.size).toBe(1);
  applyConversationFrame(feed, itemFrame("22", answeredItem("interrupted")));
  receipt.resolve(confirmation);
  await submitting;
  expect(selectOrderedMessages(feed)).toEqual([question, followUp]);
  expect(conversationMarkup(feed)).toContain(enProblemControls.retry);
  expect(conversationMarkup(feed).match(/>Formal</g)).toHaveLength(1);
  applyConversationFrame(feed, itemFrame("23", answeredItem("completed")));
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(conversationMarkup(feed)).not.toContain(enProblemControls.retry);
});

test("only unanswered blocking questions appear as outstanding beyond the loaded page", () => {
  const feed = createConversationFeed();
  const optional = { ...card, id: "optional", blocking: false, question: { ...card.question, prompt: "Optional follow-up?" } };
  const grouped = { ...question, cards: [optional, card] };
  const older = { kind: "message", message: grouped, position: "1", settled: false } as const;
  const snapshot = messageSnapshot([{ ...reply, id: 11 }]);
  snapshot.items[0]!.position = "2";
  reconcileConversationSnapshot(feed, { ...snapshot, hasEarlier: true, unsettled: [older] });
  expect(conversationMarkup(feed)).toContain(card.question.prompt);
  expect(conversationMarkup(feed)).not.toContain(optional.question.prompt);
  applyConversationFrame(feed, itemFrame("22", { ...older, settled: true, cardStates: [
    { cardId: optional.id, outcome: "pending" }, { cardId: card.id, outcome: confirmation.cardResponse },
  ] }));
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  reconcileConversationSnapshot(feed, { ...messageSnapshot([]), items: [answeredItem("completed", grouped)] });
  expect(conversationMarkup(feed)).toContain(optional.question.prompt);
  expect(conversationMarkup(feed)).not.toContain("Skipped");
});

test("independent questions keep their own retries, feedback and accepted answers", async () => {
  const feed = createConversationFeed();
  const second = { ...card, id: "second", question: { ...card.question, prompt: "How should I sign off?" } };
  const grouped = { ...question, cards: [card, second] };
  reconcileConversationSnapshot(feed, messageSnapshot([grouped]));
  const firstReceipt = Promise.withResolvers<typeof confirmation>();
  const first = submitCardResponse(feed, selection, () => firstReceipt.promise);
  const other = { ...selection, card: { ...selection.card, cardId: second.id } };
  const requests: string[] = [];
  await submitCardResponse(feed, other, async request => {
    requests.push(request.requestId);
    throw new TypeError("Lost acknowledgement");
  });
  expect(requests).toHaveLength(1);
  firstReceipt.resolve(confirmation);
  await first;
  applyConversationFrame(feed, itemFrame("22", answeredItem("running", grouped)));
  expect(conversationMarkup(feed)).toContain("Retry Formal");
  const accepted = { id: 12, cardResponse: { ...confirmation.cardResponse, card: other.card,
    botAuthored: { prompt: second.question.prompt, optionLabel: "Formal" } } };
  await submitCardResponse(feed, other, async request => {
    requests.push(request.requestId);
    return accepted;
  });
  expect(requests).toEqual([requests[0]!, requests[0]!]);
  const item = answeredItem("completed", grouped);
  item.cardStates.push(...answeredItem("completed", grouped, accepted).cardStates);
  reconcileConversationSnapshot(feed, { ...messageSnapshot([]), items: [item] });
  const markup = conversationMarkup(feed);
  expect(markup).not.toContain("Skipped");
  expect(markup).not.toContain("Casual");
  expect(markup).not.toContain("Retry Formal");
});

test("a rejected Bot Question answer shows the localized problem on that question", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const restoreNative = installNativeFixture({
    protocol, baseUrl: "https://daemon.example",
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({
    code: "question_option_unavailable", field: "selection.optionId", message: "Operator diagnostic only",
  }, { status: 400 }));
  const browser = new Window();
  try {
    await submitCardResponse(feed, selection, request => agentDaemon.respondToCard(bot.id, request, daemonScope));
    browser.document.body.innerHTML = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
      preferredLanguages: ["ja"], children: createElement(AgentConversationView, { scope: daemonScope,
        bot, feed, onMissing: () => {}, onScheduledTasksChanged: () => {}, target: undefined,
      }),
    }));
    const group = browser.document.querySelector('[role="group"][aria-describedby]');
    expect(group?.textContent).toContain("提示された選択肢から選んでください。");
    expect(group?.textContent).toContain(card.question.prompt);
    expect(browser.document.body.textContent).not.toContain("Operator diagnostic only");

    fetcher.mockResolvedValueOnce(Response.json({ code: "question_unknown_fixture", message: "Operator diagnostic only" }, { status: 400 }));
    await submitCardResponse(feed, selection, request => agentDaemon.respondToCard(bot.id, request, daemonScope));
    expect(conversationMarkup(feed)).toContain("The Agent Daemon reported an error.");
    expect(conversationMarkup(feed)).not.toContain("Operator diagnostic only");

    fetcher.mockResolvedValueOnce(Response.json({ code: "request_invalid", message: "Operator diagnostic only" }, { status: 422 }));
    await submitCardResponse(feed, selection, request => agentDaemon.respondToCard(bot.id, request, daemonScope));
    const rejected = conversationMarkup(feed);
    expect(rejected).toContain("The Agent Daemon could not read this request.");
    expect(rejected).toContain(">Try again</button>");
    expect(rejected).not.toContain("Operator diagnostic only");

    fetcher.mockResolvedValueOnce(Response.json({ code: "storage_writer_unavailable", message: "Operator diagnostic only" }, { status: 503 }));
    await submitCardResponse(feed, selection, request => agentDaemon.respondToCard(bot.id, request, daemonScope));
    expect(conversationMarkup(feed)).toContain("The Agent Daemon could not confirm the change.");
    expect(feed.cardSubmissions.get(card.id)?.request.requestId).toBeDefined();
  } finally {
    fetcher.mockRestore();
    restoreNative();
    await browser.happyDOM.close();
  }
});

test("a Card Response rejected for missing provider settings keeps the answer editable", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const problem = { code: "provider_unconfigured", message: "diagnostic" } as const;
  await submitCardResponse(feed, selection, async () => {
    throw new DaemonError(503, problem);
  });
  expect(feed.cardSubmissions.size).toBe(0);
  expect(conversationMarkup(feed)).toContain("Open Provider settings");
  expect(conversationMarkup(feed)).not.toContain(problem.message);
});

test("a certificate rejection leaves the Bot Question editable and displays the TLS remedy", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  await submitCardResponse(feed, selection, async () => {
    throw new DaemonError(undefined, { code: "shell_daemon_certificate_untrusted" });
  });
  expect(feed.cardSubmissions.size).toBe(0);
  expect(conversationMarkup(feed)).toContain("This device does not trust the Agent Daemon’s TLS certificate.");
});

test("tapping a Bot Question submits immediately and retrying a lost acknowledgment keeps the original choice", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([question]));
  const restoreNative = installNativeFixture({
    protocol, baseUrl: "https://daemon.example",
  });
  const lost = Promise.withResolvers<Response>();
  const fetcher = spyOn(globalThis, "fetch");
  fetcher.mockReturnValueOnce(lost.promise);
  fetcher.mockResolvedValueOnce(Response.json(confirmation, { status: 202 }));

  const browser = new Window();
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const globals = { window: browser, document: browser.document, HTMLElement: browser.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const root = createRoot(element as unknown as HTMLElement);
  const renderQuestion = () => act(async () => root.render(inEnglish(createElement(BotQuestionCard, {
    question: { card, messageId: question.id, outcome: "pending" },
    disabled: Boolean(feed.cardSubmissions.get(card.id)?.submitting), attempt: feed.cardSubmissions.get(card.id)?.request,
    feedback: feed.cardResponseFeedback.get(card.id),
    respond: input => submitCardResponse(feed, input, request => agentDaemon.respondToCard(bot.id, request, daemonScope)),
  }))));
  const button = (label: string) => [...element.querySelectorAll("button")].find(button => button.textContent === label)!;
  try {
    await renderQuestion();
    expect(button("Formal").disabled).toBe(false);
    await act(async () => button("Formal").click());
    expect(fetcher).toHaveBeenCalledTimes(1);
    await renderQuestion();
    expect(button("Casual").disabled).toBe(true);
    await act(async () => { lost.reject(new TypeError("Connection lost")); });
    expect(conversationMarkup(feed)).toContain("Could not confirm the answer.");

    await renderQuestion();
    expect(button("Casual").disabled).toBe(true);
    await act(async () => button("Casual").click());
    expect(fetcher).toHaveBeenCalledTimes(1);
    await act(async () => button("Try again").click());

    const requests = fetcher.mock.calls.map(([url, options]) => {
      expect(url).toBe("https://daemon.example/bots/bot/card-responses");
      expect(options?.method).toBe("POST");
      return JSON.parse(String(options?.body)) as CardResponseRequest;
    });
    expect(requests).toHaveLength(2);
    expect(requests[0]).toEqual({ ...selection, requestId: expect.stringMatching(/^[a-f\d-]{36}$/) });
    expect(requests[1]).toEqual(requests[0]);
    expect(conversationMarkup(feed).match(/>Formal</g)).toHaveLength(1);
    expect(selectOrderedMessages(feed)).toEqual([question]);
    applyConversationFrame(feed, itemFrame("22", answeredItem()));
    expect(selectOrderedMessages(feed)).toEqual([question]);
    expect(conversationMarkup(feed).match(/>Formal</g)).toHaveLength(1);
  } finally {
    await act(async () => root.unmount());
    Object.assign(globalThis, previous);
    await browser.close();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("a lone single-choice Bot Question shows search above eight options", () => {
  const options = Array.from({ length: 9 }, (_, index) => ({ id: `option-${index}`, label: `Option ${index + 1}` }));
  const render = (length: number) => renderToStaticMarkup(inEnglish(createElement(BotQuestionCard, {
    question: { card: { ...card, question: { ...card.question, options: options.slice(0, length) } },
      messageId: question.id, outcome: "pending" },
    disabled: false, attempt: undefined, respond: async () => {},
  })));
  expect(render(8)).not.toContain('type="search"');
  const nine = render(9);
  expect(nine).toContain('type="search"');
  expect(nine).toContain(">Option 9</button>");
  expect(nine).not.toContain('type="submit"');
});

test("a Bot Question form validates answers, filters options, and collapses when answered", async () => {
  const form = {
    kind: "question", id: "question-form", blocking: true, questions: [
      { id: "draft", prompt: "Which draft?", kind: "single", required: true, other: true,
        options: [{ id: "first", label: "First draft" }, { id: "second", label: "Second draft" }] },
      { id: "copies", prompt: "Which copies?", kind: "multiple", required: true, other: true,
        options: ["Digital", "Print", "Microfilm", "Audio", "Archive", "Braille", "HTML", "Markdown", "PDF"]
          .map(label => ({ id: label.toLowerCase(), label })) },
      { id: "formats", prompt: "What formats?", kind: "multiple", required: false,
        options: Array.from({ length: 8 }, (_, index) => ({ id: `format-${index}`, label: `Format ${index + 1}` })) },
      { id: "title", prompt: "What title?", kind: "text", required: true },
      { id: "notes", prompt: "Any notes?", kind: "text", required: false },
    ],
  } satisfies BotQuestion;
  const formQuestion: AgentMessage = { ...question, cards: [form] };
  const link = { messageId: formQuestion.id, cardId: form.id };
  const formResponse: { id: number; cardResponse: CardResponse } = {
    id: 11, cardResponse: {
      card: link,
      selection: [
        { questionId: "draft", optionIds: [] },
        { questionId: "copies", optionIds: ["digital", "print"] },
        { questionId: "title", optionIds: [] },
      ],
      enteredValues: { draft: { other: "My draft" }, copies: { other: "USB" }, title: { text: "Release notes" } },
      botAuthored: [
        { questionId: "draft", prompt: "Which draft?", optionLabels: [] },
        { questionId: "copies", prompt: "Which copies?", optionLabels: ["Digital", "Print"] },
        { questionId: "formats", prompt: "What formats?", optionLabels: [] },
        { questionId: "title", prompt: "What title?", optionLabels: [] },
        { questionId: "notes", prompt: "Any notes?", optionLabels: [] },
      ],
    },
  };
  const browser = new Window();
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const container = element as unknown as HTMLElement;
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const originalWindow = environment.window;
  const originalDocument = environment.document;
  const originalHTMLElement = environment.HTMLElement;
  const originalAct = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.window = browser as unknown as typeof window;
  environment.document = browser.document as unknown as Document;
  environment.HTMLElement = browser.HTMLElement as unknown as typeof HTMLElement;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(container);
  const feed = createConversationFeed();
  const requests: CardResponseRequest[] = [];
  applyConversationFrame(feed, messageFrame("20", "1", formQuestion));

  const button = (label: string) => [...container.querySelectorAll("button")].find(button => button.textContent === label);
  const submit = () => container.querySelector<HTMLButtonElement>('button[type="submit"]');
  const search = () => container.querySelector<HTMLInputElement>('input[type="search"]')!;
  const input = (field: string, label: string) => {
    const group = [...container.querySelectorAll("fieldset")].find(group => group.querySelector("legend")?.textContent === field)!;
    const id = [...group.querySelectorAll("label")].find(element => element.textContent === label)?.getAttribute("for");
    return [...group.querySelectorAll<HTMLInputElement>("input")].find(element => element.id === id)!;
  };
  const setInput = (element: HTMLInputElement, value: string) => act(async () => {
    element.value = value;
    element.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
  });
  const click = (label: string) => act(async () => { button(label)!.click(); });

  async function render() {
    const item = selectConversationTimeline(feed).find(item => item.kind === "message" && item.message === formQuestion);
    const formState = item?.kind === "message" ? item.cards?.[0] : undefined;
    if (formState?.card.kind !== "question" || formState.outcome === undefined) throw new Error("Expected a Bot Question in the Timeline");
    const question = { ...formState, card: formState.card, outcome: formState.outcome };
    await act(async () => root.render(inEnglish(createElement(BotQuestionCard, {
      question, disabled: Boolean(feed.cardSubmissions.get(question.card.id)?.submitting), attempt: feed.cardSubmissions.get(question.card.id)?.request,
      respond: input => submitCardResponse(feed, input, async request => {
        requests.push(request);
        if (requests.length === 1) throw new TypeError("Connection lost");
        return formResponse;
      }),
    }))));
  }

  try {
    await render();
    expect(submit()?.disabled).toBe(true);
    expect(container.textContent).toContain("Answers are sent to the Bot and kept in the Conversation.");
    expect(container.querySelectorAll('input[type="search"]')).toHaveLength(1);
    await click("First draft");
    expect(requests).toHaveLength(0);
    await setInput(input("Which draft?", "Other"), "  My draft  ");
    expect(button("First draft")?.getAttribute("aria-pressed")).toBe("false");
    await click("Second draft");
    expect(input("Which draft?", "Other").value).toBe("");
    await setInput(input("Which draft?", "Other"), "  My draft  ");
    await click("Digital");
    await setInput(search(), "pRi");
    expect(button("Digital")).toBeUndefined();
    await click("Print");
    await setInput(search(), "");
    expect(button("Digital")?.getAttribute("aria-pressed")).toBe("true");
    expect(button("Print")?.getAttribute("aria-pressed")).toBe("true");
    const otherInput = input("Which copies?", "Other");
    const titleInput = input("What title?", "What title?");
    await setInput(otherInput, "USB");
    await setInput(titleInput, "  ");
    expect(submit()?.disabled).toBe(true);
    expect(titleInput.getAttribute("aria-invalid")).toBe("true");
    expect(container.textContent).toContain("Answer “What title?” to continue.");
    await setInput(titleInput, "📝".repeat(1025));
    expect(submit()?.disabled).toBe(true);
    await setInput(titleInput, `Release notes${" ".repeat(1024)}`);
    expect(titleInput.getAttribute("aria-invalid")).toBeNull();
    expect(container.textContent).not.toContain("Answer “What title?” to continue.");
    expect(submit()?.disabled).toBe(false);
    for (const field of [titleInput, otherInput]) {
      const enter = new browser.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
      await act(async () => {
        field.focus();
        field.dispatchEvent(enter as unknown as Event);
      });
      expect(enter.defaultPrevented).toBe(true);
    }
    expect(requests).toHaveLength(0);
    await click("Submit");
    expect(requests[0]).toEqual({ card: link, requestId: expect.any(String), answers: [
      { questionId: "draft", other: "My draft" },
      { questionId: "copies", optionIds: ["digital", "print"], other: "USB" },
      { questionId: "title", text: "Release notes" },
    ] });
    await render();
    expect(input("Which draft?", "Other").disabled).toBe(true);
    await click("Retry answer");
    expect(requests[1]).toEqual(requests[0]);
    await render();
    expect(container.querySelector("form")).toBeNull();
    expect(container.textContent).toContain("Any notes?");
    expect(container.textContent).toContain("My draft");
    expect(container.textContent).toContain("USB");
    expect(container.textContent).toContain("Release notes");
    expect(container.textContent).toContain("Digital");
    expect(container.textContent).toContain("Print");
    expect(container.textContent).not.toContain("First draft");
    expect(container.textContent).not.toContain("PDF");
    applyConversationFrame(feed, itemFrame("21", answeredItem("completed", formQuestion, formResponse)));
    expect(selectConversationTimeline(feed)).toHaveLength(1);
    expect(conversationMarkup(feed).match(/>Release notes</g)).toHaveLength(1);
  } finally {
    await act(async () => root.unmount());
    environment.window = originalWindow;
    environment.document = originalDocument;
    environment.HTMLElement = originalHTMLElement;
    if (originalAct === undefined) delete environment.IS_REACT_ACT_ENVIRONMENT;
    else environment.IS_REACT_ACT_ENVIRONMENT = originalAct;
    await browser.happyDOM.abort();
  }
});

test("messages from another device and duties update from the per-Bot snapshot cursor", () => {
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

type SessionOptions = Partial<Pick<ConversationTransport, "timelinePage" | "send" | "follow" | "retry">> & {
  waitForSnapshot?: () => Promise<void>;
  providerMissing?: boolean;
  feed?: ConversationFeed;
  scope?: typeof daemonScope;
  cache?: CachedConversationTimeline;
  target?: { messageId: string };
  onBotChanged?: (bot: AgentBot) => void;
};

type Session = ReturnType<typeof useConversationSession>;
type OpenConversation = (snapshot: WireConversationSnapshot, options?: SessionOptions) => Promise<{
  session: () => Session;
  gestures: string[];
  receive: (...frames: ConversationFrame[]) => Promise<void>;
  scrollEarlier: () => Promise<void>;
}>;

async function withConversationSession(run: (open: OpenConversation) => Promise<void>, render?: (session: Session) => ReactNode) {
  const browser = new Window();
  const container = browser.document.createElement("div") as unknown as HTMLElement;
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const originalWindow = environment.window;
  const originalAct = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.window = browser as unknown as typeof window;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(container);
  let current!: Session;
  const gestures: string[] = [];
  const unexpected = () => { throw new Error("Unexpected Conversation request"); };

  function Conversation({ botId, scope, feed, transport, cache, target, onBotChanged, providerMissing }: {
    botId: string;
    providerMissing: boolean;
    scope: typeof daemonScope;
    feed: ConversationFeed;
    transport: ConversationTransport;
    cache: CachedConversationTimeline | undefined;
    target: SessionOptions["target"];
    onBotChanged: SessionOptions["onBotChanged"];
  }) {
    current = useConversationSession(botId, feed, { scope, transport, cache, onMissing: unexpected, target, onBotChanged, providerMissing });
    const { avatar } = current;
    useLayoutEffect(() => { if (avatar.cue) gestures.push(avatar.cue.kind); }, [avatar]);
    return render?.(current) ?? null;
  }

  try {
    await run(async (snapshot, { feed = createConversationFeed(), scope = daemonScope, cache, target, onBotChanged, waitForSnapshot,
      timelinePage = unexpected, send = unexpected, retry = unexpected, follow, providerMissing = false } = {}) => {
      let deliver!: (frame: ConversationFrame) => void;
      const transport: ConversationTransport = {
        conversation: async () => {
          if (waitForSnapshot) await waitForSnapshot();
          return snapshot;
        },
        timelinePage,
        send,
        retry,
        follow: async (_botId, cursor, signal, connected, received) => {
          expect(cursor).toBe(snapshot.cursor);
          deliver = received;
          if (follow) return follow(_botId, cursor, signal, connected, received);
          connected();
          received({ event: "caught_up", data: null });
          await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
        },
      };
      await act(async () => root.render(createElement(Conversation, {
        botId: snapshot.bot.id, scope, feed, transport, cache, target, onBotChanged, providerMissing,
      })));
      if (!waitForSnapshot) expect(current.connection).toBe("connected");
      return {
        session: () => current,
        gestures,
        receive: (...frames) => act(async () => { for (const frame of frames) deliver(frame); }),
        scrollEarlier: () => act(async () => { current.loadEarlier(); }),
      };
    });
  } finally {
    await act(async () => root.unmount());
    environment.window = originalWindow;
    if (originalAct === undefined) delete environment.IS_REACT_ACT_ENVIRONMENT;
    else environment.IS_REACT_ACT_ENVIRONMENT = originalAct;
    await browser.happyDOM.abort();
  }
}

type Entrance = {
  node: HTMLElement; frames: Keyframe[]; timing: KeyframeAnimationOptions; cancelled: boolean; onfinish?: () => void;
};

async function withConversationRows(run: (open: OpenConversation, effects: Entrance[], viewport: () => HTMLElement) => Promise<void>) {
  const effects: Entrance[] = [];
  let viewport!: HTMLElement;
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: "static" } } });
  client.setQueryData(daemonQueries.vault(daemonScope).queryKey, []);
  await withConversationSession(async open => {
    const previousElement = globalThis.HTMLElement;
    globalThis.HTMLElement = window.HTMLElement;
    const prototype = window.HTMLElement.prototype;
    const original = Object.getOwnPropertyDescriptor(prototype, "animate");
    Object.defineProperty(prototype, "animate", { configurable: true, value(this: HTMLElement, frames: Keyframe[], timing: KeyframeAnimationOptions) {
      const effect = { node: this, frames, timing, cancelled: false, cancel() { this.cancelled = true; } };
      effects.push(effect);
      return effect;
    } });
    try {
      await run(open, effects, () => viewport);
    } finally {
      globalThis.HTMLElement = previousElement;
      if (original) Object.defineProperty(prototype, "animate", original);
      else Reflect.deleteProperty(prototype, "animate");
      await act(async () => setMotion("full"));
      client.clear();
    }
  }, session => inEnglish(createElement(QueryClientProvider, { client }, createElement(MotionProvider, {
    children: createElement(MessageScrollerProvider, { autoScroll: true }, createElement(MessageScrollerViewport, {
      ref: node => { if (node) viewport = node; },
    }, createElement(MessageScrollerContent, {}, createElement(ConversationRows, { session, bot, scope: daemonScope })))),
  }))));
}

test("live replies stagger inner content at Full, fade at Reduced and stop at Off", async () => {
  await withConversationRows(async (open, effects, viewport) => {
    const { receive } = await open(messageSnapshot([user]));
    expect(effects).toHaveLength(0);
    await receive(messageFrame("22", "2", { ...question, text: reply.text }));
    const row = viewport().querySelector('[data-message-id="10"]')!;
    expect(effects).toHaveLength(2);
    expect(effects[0]!.node.textContent).toContain(reply.text);
    expect(effects[1]!.node.textContent).toContain(card.question.prompt);
    expect(effects[1]!.timing.delay).toBeGreaterThan(Number(effects[0]!.timing.delay));
    for (const { node, frames } of effects) {
      expect(row.contains(node) && row !== node).toBe(true);
      expect(frames[0]?.opacity).toBe(0);
      expect(frames[0]?.transform).toContain("translateY");
    }
    await act(async () => setMotion("reduced"));
    expect(effects.every(effect => effect.cancelled)).toBe(true);
    await receive(messageFrame("23", "3", plain));
    expect(effects.at(-1)?.frames).toEqual([{ opacity: 0 }, { opacity: 1 }]);
    await act(async () => setMotion("off"));
    expect(effects.at(-1)?.cancelled).toBe(true);
    await receive(messageFrame("24", "4", reply));
    await act(async () => setMotion("full"));
    expect(effects).toHaveLength(3);
  });
});

test("Activity Status crossfades phrases, kinds and clears, then hands off to a batched final reply", async () => {
  await withConversationRows(async (open, effects, viewport) => {
    const { receive, gestures } = await open(messageSnapshot([]));
    const work = (id: string, status: string) => messageFrame(id, "1", user, { messageId: user.id, status });
    const turnId = "review";
    const status = () => viewport().querySelector('[role="status"]');
    await receive(work("22", "running"));
    expect(status()?.textContent).toBe("Working…");
    const text = "Checking the draft";
    for (const kind of ["reading", "searching"] as const) {
      effects.length = 0;
      await receive({ event: "activity_status", data: { turnId, kind, text } });
      expect(status()?.textContent).toContain(text);
      expect(effects.map(effect => effect.frames)).toContainEqual([{ opacity: 0 }, { opacity: 1 }]);
      const exit = effects.find(effect => effect.frames[0]?.opacity === 1);
      expect(exit?.frames).toEqual([{ opacity: 1 }, { opacity: 0 }]);
      await act(async () => exit!.onfinish!());
      expect(status()?.textContent).toBe(text);
    }
    await receive({ event: "activity_status", data: { turnId, text: null } });
    expect(status()?.textContent).toContain("Working…");
    await receive({ id: "23", event: "committed", data: { turnId, segment: 0 } }, { id: "24", event: "settled", data: { turnId } });
    expect(status()).not.toBeNull();
    expect(gestures).toEqual([]);
    effects.length = 0;
    await receive(messageFrame("25", "2", reply), work("26", "completed"));
    expect(status()).toBeNull();
    expect(viewport().querySelector('[data-message-id="activity-status"]')).toBeNull();
    const exit = effects.find(effect => effect.frames[0]?.opacity === 1);
    expect(exit?.node.textContent).toBe("Working…");
    expect(exit?.node.getAttribute("aria-hidden")).toBe("true");
    expect(exit?.node.closest('[data-message-id]')?.getAttribute("data-message-id")).toBe("9");
    expect(effects.some(effect => effect.node.textContent === reply.text)).toBe(true);
    expect(gestures).toEqual(["done"]);
    await act(async () => setMotion("off"));
    expect(viewport().textContent).not.toContain("Working…");
  });
});

test("separate Interim Reply and empty completion keep Activity Status tied to work", async () => {
  await withConversationRows(async (open, effects, viewport) => {
    const { receive, gestures } = await open(messageSnapshot([user]));
    const work = (id: string, status: string) => messageFrame(id, "1", user, { messageId: user.id, status });
    await receive(work("22", "running"));
    await receive(messageFrame("23", "2", reply));
    expect(effects[0]?.node.textContent).toBe(reply.text);
    expect(viewport().textContent).toContain("Working…");
    await receive({ id: "24", event: "committed", data: { background: true } });
    expect(viewport().textContent).toContain("Working…");
    expect(gestures).toEqual([]);
    await receive(work("25", "completed"));
    expect(viewport().textContent).not.toContain("Working…");
    expect(effects).toHaveLength(1);
    expect(gestures).toEqual(["done"]);
  });
});

test("unavailable animations leave final content and a failure ends Activity Status immediately", async () => {
  await withConversationRows(async (open, effects, viewport) => {
    Object.defineProperty(window.HTMLElement.prototype, "animate", { configurable: true, value: undefined });
    const { receive, gestures } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    await receive({ event: "activity_status", data: { turnId: "draft", text: "Reading the draft" } });
    expect(viewport().textContent).toContain(user.text);
    expect(viewport().querySelector('[role="status"]')?.textContent).toBe("Reading the draft");
    await receive(messageFrame("23", "1", user, { messageId: user.id, status: "failed" }));
    expect(viewport().textContent).not.toContain("Reading the draft");
    expect(effects).toHaveLength(0);
    expect(gestures).toEqual([]);
  });
});

test("scrolled-away arrivals stay still when returning to the end", async () => {
  await withConversationRows(async (open, effects, viewport) => {
    const { receive } = await open(messageSnapshot([user]));
    const view = viewport();
    const row = view.querySelector<HTMLElement>('[data-message-id="5"]')!;
    const scrollTo = scrollGeometry(view, { clientHeight: 200, scrollHeight: 800 });
    row.getBoundingClientRect = () => new window.DOMRect(0, -view.scrollTop, 400, 800);
    await act(async () => {
      view.dispatchEvent(new window.WheelEvent("wheel", { bubbles: true, deltaY: -300 }));
    });
    await scrollTo(300);
    expect(view.dataset.scrollable).toContain("end");
    await receive(messageFrame("22", "2", reply));
    expect(view.scrollTop).toBe(300);
    await scrollTo(600);
    expect(view.dataset.scrollable).not.toContain("end");
    expect(effects).toHaveLength(0);
    await receive(messageFrame("23", "3", plain));
    expect(effects).toHaveLength(1);
    expect(effects[0]?.node.textContent).toBe(plain.text);
  });
});

test("a live Credential Request delivered immediately after catch-up enters only once", async () => {
  await withConversationRows(async (open, effects) => {
    const credentialRequest: CredentialRequest = {
      id: "capture", bot: bot.id, status: "pending", kind: "custom", persistence: "vault",
      label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
    };
    const item = { kind: "credential_request", position: "1", settled: false, credentialRequest } as const;
    const { receive } = await open(messageSnapshot([]), {
      follow: async (_, _cursor, signal, connected, deliver) => {
        connected();
        deliver({ event: "caught_up", data: null });
        deliver(itemFrame("22", item));
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    expect(effects).toHaveLength(1);
    await receive(itemFrame("23", { ...item, settled: true, credentialRequest: { ...credentialRequest, status: "declined" } }));
    expect(effects).toHaveLength(1);
  });
});

test("following the end survives a live reply, status removal and late measurement", async () => {
  const original = globalThis.ResizeObserver;
  let measure!: () => void;
  globalThis.ResizeObserver = class {
    constructor(private readonly resize: () => void) {}
    observe(node: HTMLElement) { if (node.getAttribute("role") === "log") measure = this.resize; }
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  try {
    await withConversationRows(async (open, _effects, viewport) => {
      const { receive } = await open(messageSnapshot([user]));
      const view = viewport();
      const resize = async (height: number) => {
        scrollGeometry(view, { clientHeight: 200, scrollHeight: height });
        await act(async () => {
          measure();
          await new Promise(resolve => window.requestAnimationFrame(resolve));
        });
        expect(view.scrollTop).toBe(height - 200);
      };
      await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
      await resize(400);
      await receive(messageFrame("23", "2", reply));
      await resize(1200);
      await receive(messageFrame("24", "1", user, { messageId: user.id, status: "completed" }));
      await resize(1150);
      await resize(1600);
    });
  } finally {
    if (original) globalThis.ResizeObserver = original;
    else Reflect.deleteProperty(globalThis, "ResizeObserver");
  }
});

test("only first live Timeline deliveries enter, including batched work and settlement", async () => {
  await withConversationSession(async open => {
    const { session, receive } = await open(messageSnapshot([user]), {
      follow: async (_, _cursor, signal, connected) => {
        connected();
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    const arrivals = () => session().timeline.flatMap(part => part.liveArrival && part.kind === "message" ? [part.message.id] : []);
    expect(arrivals()).toEqual([]);
    await receive(messageFrame("22", "2", reply));
    expect(arrivals()).toEqual([]);
    await receive({ event: "caught_up", data: null }, messageFrame("23", "1", user), messageFrame("24", "2", reply));
    expect(arrivals()).toEqual([]);
    const work = (id: string, status: string) => messageFrame(id, "3", plain, { messageId: plain.id, status });
    await receive(work("25", "queued"), work("26", "running"));
    expect(arrivals()).toEqual([plain.id]);
    await receive(work("26", "running"), work("27", "completed"));
    expect(arrivals()).toEqual([]);
    await receive(messageFrame("28", "4", question), messageFrame("29", "5", answer));
    expect(arrivals()).toEqual([question.id, answer.id]);
    await receive(itemFrame("30", { ...answeredItem(), position: "4" }));
    expect(arrivals()).toEqual([]);
  });
});

test("pending promotion, earlier history and Bot Card revisions never enter", async () => {
  const snapshot = messageSnapshot([plain]);
  snapshot.hasEarlier = true;
  snapshot.items[0]!.position = "3";
  const pending = { kind: "message", position: "2", message: question, settled: false } as const;
  snapshot.unsettled.push(pending);
  await withConversationSession(async open => {
    const { session, receive, scrollEarlier } = await open(snapshot, {
      timelinePage: async () => ({ items: [...messageSnapshot([user]).items, pending], hasEarlier: false }),
    });
    expect(session().pending[0]?.liveArrival).toBeUndefined();
    await receive(itemFrame("22", pending));
    expect(session().pending[0]?.liveArrival).toBeUndefined();
    await scrollEarlier();
    expect(session().pending).toHaveLength(0);
    expect(session().timeline).toHaveLength(3);
    expect(session().timeline.some(part => part.liveArrival)).toBe(false);
    const revision = (revision: number): AgentMessage => ({ ...reply, cards: [{
      kind: "bot_card", id: "summary", summary: "Totals", catalogVersion: 1, revision, messages: [],
    }] });
    await receive(messageFrame("23", "4", revision(1)));
    expect(session().timeline.at(-1)?.liveArrival).toBe(true);
    await receive(messageFrame("24", "4", revision(2)));
    expect(session().timeline.at(-1)?.liveArrival).toBeUndefined();
  });
});

test("the Bot Avatar follows work through an Interim Reply and ignores legacy snapshot text", async () => {
  await withConversationSession(async open => {
    const { receive, session, gestures } = await open({ ...messageSnapshot([]), provisional: conversationSnapshot.provisional });
    const work = (id: string, status: string) => messageFrame(id, "1", user, { messageId: user.id, status });
    expect(session().avatar).toEqual({ pose: "idle" });
    await receive(work("22", "queued"));
    expect(session().avatar).toEqual({ pose: "queued" });
    await receive(work("23", "running"));
    expect(session().avatar).toEqual({ pose: "working" });
    const working = session().avatar;
    await receive({ id: "24", event: "committed", data: { turnId: "draft", segment: 0, interim: true } });
    expect(session().avatar).toBe(working);
    for (const [kind, pose] of [
      ["thinking", "thinking"], ["searching", "searching"], ["reading", "reading"], ["writing", "writing"],
      ["using_computer", "executing"], ["using_app", "working"], ["contacting_service", "working"],
      ["delegating", "working"], ["running_command", "executing"],
    ] as const) {
      await receive({ event: "activity_status", data: { turnId: "draft", kind, text: null } });
      expect(session().avatar.pose).toBe(pose);
    }
    await receive(work("25", "waiting"));
    expect(session().avatar.pose).toBe("waiting");
    await receive({ event: "activity_status", data: { turnId: "draft", text: "Searching for approvals" } });
    expect(session().avatar).toEqual({ pose: "waiting" });
    expect(session().activityStatus?.text).toBe("Searching for approvals");
    const approval = (id: string, position: string, status: "pending" | "allowed") => itemFrame(id, {
      kind: "approval", position, settled: status === "allowed", approval: {
        id: position, bot: bot.id, botName: bot.name, tool: "write", target: "Workspace",
        operation: "Save report", status, reason: "Requires approval.",
      },
    });
    await receive(approval("26", "2", "pending"));
    expect(session().timeline.at(-1)?.liveArrival).toBe(true);
    await receive(approval("27", "3", "pending"));
    await receive(approval("28", "2", "allowed"));
    expect(session().avatar).toEqual({ pose: "attention" });
    expect(session().waitingForUser).toBe(true);
    await receive(approval("29", "3", "allowed"));
    expect(session().timeline.some(part => part.liveArrival)).toBe(false);
    expect(session().avatar).toEqual({ pose: "waiting" });
    expect(session().waitingForUser).toBe(false);
    await receive({ id: "30", event: "settled", data: { turnId: "draft" } });
    expect(gestures).toEqual([]);
    await receive(work("31", "completed"));
    expect(gestures).toEqual(["done"]);
    expect(session().avatar).toEqual({ pose: "idle" });
    await receive(work("31", "completed"));
    await receive(work("32", "completed"));
    await receive(messageFrame("33", "4", plain, { messageId: plain.id, status: "running" }));
    expect(session().avatar).toEqual({ pose: "working" });
    expect(gestures).toEqual(["done"]);
  });
});

test("replayed work and legacy streams cannot trigger done before Conversation catch-up", async () => {
  await withConversationSession(async open => {
    const { receive, gestures, session } = await open(messageSnapshot([]), {
      follow: async (_, _cursor, signal, connected) => {
        connected();
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    const work = (id: string, status: string) => messageFrame(id, "1", user, { messageId: user.id, status });
    await receive(work("22", "queued"), work("23", "completed"));
    expect(gestures).toEqual([]);
    await receive(work("24", "running"));
    expect(session().avatar.pose).toBe("working");
    await receive({ event: "caught_up", data: null }, work("25", "completed"));
    expect(gestures).toEqual([]);
    await receive(messageFrame("26", "2", plain, { messageId: plain.id, status: "queued" }));
    await receive(messageFrame("27", "2", plain, { messageId: plain.id, status: "completed" }));
    expect(gestures).toEqual(["done"]);
  });
});

test("only the last completed message of an observed batch can trigger done", async () => {
  await withConversationSession(async open => {
    const { receive, session, gestures } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "waiting" }));
    await receive(messageFrame("23", "2", plain, { messageId: plain.id, status: "queued" }));
    expect(session().avatar.pose).toBe("waiting");
    await receive(messageFrame("24", "1", user, { messageId: user.id, status: "completed" }));
    expect(session().avatar.pose).toBe("queued");
    expect(gestures).toEqual([]);
    await receive(messageFrame("25", "2", plain, { messageId: plain.id, status: "completed" }));
    expect(gestures).toEqual(["done"]);
  });
});

test("cancelled computer help settles work without playing done, even in one delivery", async () => {
  await withConversationSession(async open => {
    const { session, gestures, receive } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    const help = { id: "verification", reason: { kind: "verification" } } as const;
    await receive(itemFrame("23", { kind: "computer_help", position: "2", settled: false, help: { ...help, status: "pending" } }));
    expect(session().timeline.at(-1)?.liveArrival).toBe(true);
    expect(session().avatar.pose).toBe("attention");
    await receive(
      itemFrame("24", { kind: "computer_help", position: "2", settled: true, help: { ...help, status: "cancelled" } }),
      { id: "25", event: "settled", data: { turnId: "help" } },
      messageFrame("26", "1", user, { messageId: user.id, status: "completed" }),
    );
    expect(session().avatar.pose).toBe("idle");
    expect(gestures).toEqual([]);
  });
});

test.each(["timeline", "pending"] as const)("the Avatar distinguishes blocking decisions from optional choices in the %s", async area => {
  const snapshot = messageSnapshot([user]);
  const { summary, components, responses } = botCardVectors.find(vector => vector.name === "independent actions")!.card;
  const surfaceId = "actions";
  const actions: BotCardPart = {
    kind: "bot_card", id: surfaceId, summary, catalogVersion: 1, revision: 1,
    responses: responses as NonNullable<BotCardPart["responses"]>, messages: [
      { version: "1.0", createSurface: { surfaceId, catalogId: "https://metheus.app/bot-card/v1" } },
      { version: "1.0", updateComponents: { surfaceId, components: components.map(({ id, component, properties }) => ({ id, component, ...properties })) } },
    ] as BotCardPart["messages"],
  };
  const item = { kind: "message", position: "2", settled: false, message: question } as const;
  if (area === "pending") {
    snapshot.hasEarlier = true;
    snapshot.items[0]!.position = "3";
    snapshot.unsettled.push(item);
  } else snapshot.items.push(item);
  await withConversationSession(async open => {
    const { receive, session } = await open(snapshot);
    expect(session().avatar.pose).toBe("attention");
    expect(session().waitingForUser).toBe(false);
    await receive(messageFrame("22", "2", { ...question, cards: [{ ...card, blocking: false }] }));
    expect(session().avatar.pose).toBe("idle");
    const message = { ...question, cards: [actions] };
    await receive(messageFrame("23", "2", message));
    expect(session().avatar.pose).toBe("attention");
    await receive(itemFrame("24", { ...item, message, cardStates: [
      { cardId: surfaceId, groupId: "release", outcome: "skipped" },
      { cardId: surfaceId, groupId: "monitor", outcome: "pending" },
    ] }));
    expect(session().avatar.pose).toBe("idle");
  });
});

test("a Bot failure stays blocked across reconnect without adding a retry notice, until new work succeeds", async () => {
  await withConversationSession(async open => {
    const work = { messageId: user.id, status: "failed", problem: { code: "turn_bot_failed", message: "Diagnostic" } } as const;
    const first = await open(messageSnapshot([]));
    await first.receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    await first.receive(messageFrame("23", "1", user, work));
    expect(first.session().avatar.pose).toBe("blocked");
    const { session, receive } = await open({ ...messageSnapshot([user], "23"), work: [work] });
    expect(session().avatar.pose).toBe("blocked");
    await receive(messageFrame("24", "2", plain, { messageId: plain.id, status: "running" }));
    await receive(messageFrame("25", "2", plain, { messageId: plain.id, status: "completed" }));
    expect(session().avatar.pose).toBe("idle");
  });
});

test("the Avatar separates unrecognized work, provider setup, failed writes and current retries from historical errors", async () => {
  const problem = { code: "turn_provider_rate_limited", message: "Diagnostic" } as const;
  const retries: number[] = [];
  const snapshot = messageSnapshot([user, plain]);
  snapshot.items = [
    { kind: "message", message: user, position: "1", settled: true, work: { messageId: user.id, status: "failed", problem } },
    { kind: "message", message: plain, position: "2", settled: true, work: { messageId: plain.id, status: "completed" } },
  ];
  await withConversationSession(async open => {
    const { session, gestures, receive } = await open(snapshot, { retry: async (_, id) => { retries.push(id); } });
    expect(session().avatar.pose).toBe("idle");
    const next = { ...user, id: 15 };
    const update = (id: string, status: string, reason?: string) => messageFrame(id, "3", next, {
      messageId: next.id, status, ...(reason && { reason }),
    });
    await receive(update("22", "future_status"));
    expect(session().avatar.pose).toBe("unknown");
    await receive(update("23", "queued", "provider_unconfigured"));
    expect(session().avatar.pose).toBe("blocked");
    await receive(update("24", "running"));
    expect(session().avatar.pose).toBe("working");
    await receive(update("25", "interrupted"));
    expect(session().avatar.pose).toBe("blocked");
    await act(async () => session().retry(next.id));
    expect(retries).toEqual([next.id]);
    await receive(update("26", "queued"));
    expect(session().avatar.pose).toBe("queued");
    await receive(update("27", "failed"));
    expect(session().avatar.pose).toBe("blocked");
    await receive(update("28", "running"));
    await receive({ event: "error", data: { code: "turn_result_unsaved", message: "Diagnostic", turnId: "write" } });
    await receive(update("29", "completed"));
    expect(session().avatar.pose).toBe("blocked");
    expect(gestures).toEqual([]);
    await receive(messageFrame("30", "4", { ...plain, id: 16 }, { messageId: 16, status: "running" }));
    await receive(messageFrame("31", "4", { ...plain, id: 16 }, { messageId: 16, status: "completed" }));
    expect(session().avatar.pose).toBe("idle");
    expect(gestures).toEqual(["done"]);
  });
});

test("an outstanding request, mismatched work or a failed sibling prevents completion", async () => {
  await withConversationSession(async open => {
    const { receive, session, gestures } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    await receive({ event: "native_desktop_consent", data: true });
    await receive(messageFrame("23", "1", user, { messageId: user.id, status: "completed" }));
    expect(session().avatar.pose).toBe("attention");
    await receive({ event: "native_desktop_consent", data: false });
    await receive(messageFrame("24", "2", plain, { messageId: plain.id, status: "running" }));
    await receive(messageFrame("25", "2", plain, { messageId: user.id, status: "completed" }));
    await receive(messageFrame("26", "2", plain, { messageId: plain.id, status: "completed" }));
    await receive(messageFrame("27", "1", user, { messageId: user.id, status: "running" }));
    await receive(messageFrame("28", "2", plain, { messageId: plain.id, status: "running" }));
    await receive(messageFrame("29", "1", user, { messageId: user.id, status: "failed" }));
    await receive(messageFrame("30", "2", plain, { messageId: plain.id, status: "completed" }));
    expect(session().avatar.pose).toBe("blocked");
    expect(gestures).toEqual([]);
  });
});

test("a retry can clear a failure while a sibling is still working without celebrating the mixed batch", async () => {
  await withConversationSession(async open => {
    const { receive, gestures, session } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    await receive(messageFrame("23", "2", plain, { messageId: plain.id, status: "waiting" }));
    await receive(messageFrame("24", "1", user, { messageId: user.id, status: "interrupted" }));
    await receive(messageFrame("25", "1", user, { messageId: user.id, status: "queued" }));
    await receive(messageFrame("26", "2", plain, { messageId: plain.id, status: "completed" }));
    await receive(messageFrame("27", "1", user, { messageId: user.id, status: "completed" }));
    expect(session().avatar.pose).toBe("idle");
    expect(gestures).toEqual([]);
  });
});

test("question work drives activity and retries without a user message", async () => {
  await withConversationSession(async open => {
    const retries: number[] = [];
    const { receive, session } = await open(messageSnapshot([question]), { retry: async (_, id) => { retries.push(id); } });
    await receive(itemFrame("22", answeredItem("running")));
    expect(session().avatar.pose).toBe("working");
    await receive(itemFrame("23", answeredItem("interrupted")));
    expect(session().avatar.pose).toBe("blocked");
    const part = session().timeline[0];
    if (part?.kind !== "message") throw new Error("Missing question");
    await act(async () => session().retry(part.cards![0]!.work!.messageId));
    expect(retries).toEqual([confirmation.id]);
    await receive(itemFrame("24", answeredItem("queued")), itemFrame("25", answeredItem("completed")));
    expect(session().avatar.pose).toBe("idle");
    expect(visibleMessages(session())).toEqual([question]);
  });
});

test("the Avatar never backfills done after a pending question closes", async () => {
  await withConversationSession(async open => {
    const { receive, gestures } = await open(messageSnapshot([]));
    await receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    await receive(messageFrame("23", "2", question));
    await receive(
      messageFrame("24", "1", user, { messageId: user.id, status: "completed" }),
      itemFrame("25", { ...answeredItem(), position: "2" }),
    );
    await receive({ id: "26", event: "settled", data: { turnId: "reply" } });
    expect(gestures).toEqual([]);
  });
});

test("changing connection generation or Bot forgets live batches and ignores the old stream", async () => {
  await withConversationSession(async open => {
    const first = await open(messageSnapshot([]));
    await first.receive(messageFrame("22", "1", user, { messageId: user.id, status: "running" }));
    const scope = { ...daemonScope, connectionGeneration: "1" };
    expect(first.session().timeline[0]?.liveArrival).toBe(true);
    const next = await open(messageSnapshot([user]), { scope });
    expect(next.session().timeline[0]?.liveArrival).toBeUndefined();
    await first.receive(messageFrame("23", "1", user, { messageId: user.id, status: "running" }));
    expect(next.session().avatar.pose).toBe("idle");
    await next.receive(messageFrame("23", "1", user, { messageId: user.id, status: "completed" }));
    await next.receive(messageFrame("24", "2", plain, { messageId: plain.id, status: "queued" }));
    expect(next.session().timeline.at(-1)?.liveArrival).toBe(true);
    const other = await open({ ...messageSnapshot([plain]), bot: { ...bot, id: "other" } }, { scope });
    expect(other.session().timeline[0]?.liveArrival).toBeUndefined();
    await next.receive(messageFrame("25", "2", plain, { messageId: plain.id, status: "completed" }));
    expect(other.session().avatar).toEqual({ pose: "idle" });
    expect(other.gestures).toEqual([]);
  });
});

test("the Conversation publishes a live Bot avatar edit and rename to the workspace", async () => {
  const profiles: AgentBot[] = [];
  await withConversationSession(async open => {
    const { receive, session } = await open(messageSnapshot([]), { onBotChanged: profile => profiles.push(profile) });
    const edited = { ...bot, avatar: metheusAvatar };
    await receive({ id: "22", event: "bot", data: edited });
    expect(profiles.at(-1)).toEqual(edited);
    const renamed = { ...edited, name: "Release editor" };
    await receive({ id: "23", event: "bot", data: renamed });
    expect(session().bot).toEqual(renamed);
    expect(profiles.at(-1)).toEqual(renamed);
  });
});

test("an unreadable event stream keeps its problem visible until the Conversation reconnects", async () => {
  const first = Promise.withResolvers<void>();
  const reconnected = Promise.withResolvers<void>();
  let firstAttempt = true;
  let stale!: (frame: ConversationFrame) => void;
  await withConversationSession(async open => {
    const snapshot = messageSnapshot([user]);
    snapshot.work = [{ messageId: user.id, status: "running" }];
    const { session, receive, gestures } = await open(snapshot, {
      follow: async (_botId, _cursor, signal, connected, received) => {
        connected();
        if (firstAttempt) {
          firstAttempt = false;
          stale = received;
          received({ event: "caught_up", data: null });
          await first.promise;
          return;
        }
        reconnected.resolve();
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    await receive(messageFrame("22", "2", reply));
    expect(session().timeline.at(-1)?.liveArrival).toBe(true);
    await act(async () => first.reject(new DaemonError(200, { code: "shell_daemon_response_invalid" })));
    expect(session().connection).toBe("offline");
    expect(session().connectionProblem).toEqual({ code: "shell_daemon_response_invalid" });
    expect(session().avatar.pose).toBe("unknown");
    await act(async () => reconnected.promise);
    expect(session().connection).toBe("connected");
    expect(session().connectionProblem).toBeUndefined();
    await act(async () => stale(messageFrame("22", "1", user, { messageId: user.id, status: "completed" })));
    expect(session().avatar.pose).toBe("working");
    await receive(messageFrame("22", "2", reply));
    expect(session().timeline.at(-1)?.liveArrival).toBeUndefined();
    await receive(messageFrame("23", "1", user, { messageId: user.id, status: "completed" }));
    expect(session().avatar.pose).toBe("idle");
    expect(gestures).toEqual([]);
  });
});

test("legacy fragments are ignored during replay and live delivery, and the committed reply appears once", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, { ...messageSnapshot([user]), provisional: conversationSnapshot.provisional });
  const { turnId, segment } = conversationSnapshot.provisional[0]!;
  const legacy = { turnId, segment };
  const sse = (event: string, data: unknown, id?: string) =>
    `${id ? `id: ${id}\n` : ""}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
  const item = sse("item", { kind: "message", position: "2", settled: true, message: reply }, "23");
  const restoreNative = installNativeFixture({ protocol, baseUrl: "https://daemon.example" });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(
    sse("fragment_snapshot", { ...legacy, text: "Partial" }) + sse("caught_up", null) +
    sse("fragment", { ...legacy, text: " text" }) + sse("fragment_discarded", legacy) +
    sse("committed", { ...reply, ...legacy }, "22") + item + item +
    sse("fragment", { ...legacy, text: "Late text" }) + sse("settled", { turnId }, "24"),
    { headers: { "content-type": "text/event-stream" } },
  ));
  try {
    const delivered: [event: string, cursor: string, replies: number][] = [];
    await followConversation(bot.id, feed.cursor, AbortSignal.timeout(1000), () => {}, frame => {
      applyConversationFrame(feed, frame);
      const markup = conversationMarkup(feed);
      expect(markup).not.toContain("Draft reply");
      expect(markup).not.toContain("Partial");
      expect(markup).not.toContain("Late text");
      delivered.push([frame.event, feed.cursor, markup.split(reply.text).length - 1]);
    }, daemonScope);
    expect(delivered).toEqual([
      ["caught_up", "21", 0], ["committed", "22", 0], ["item", "23", 1], ["settled", "24", 1],
    ]);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

const chatWait = {
  oldestMessageId: user.id, latestMessageId: user.id, messageCount: 1, pendingSinceMs: 1000,
  rootTurnId: null, rootBlockers: [],
};

const waitScope = { ...daemonScope, connectionGeneration: "603" };
const chatWaitProtocol = { version: 19, minDaemonVersion: 15 };

test("lagged stream closure, resubscription and Bot or generation changes invalidate ChatWait callbacks", async () => {
  recordDaemonHealthProtocol(waitScope, 19);
  const newScope = { ...waitScope, connectionGeneration: "604" };
  recordDaemonHealthProtocol(newScope, 19);
  await withConversationSession(async open => {
    const lagged = Promise.withResolvers<void>();
    const streams: ((frame: ConversationFrame) => void)[] = [];
    const feed = createConversationFeed();
    const wait = { event: "chat_wait", data: chatWait } as const;
    const first = await open(messageSnapshot([user]), {
      scope: waitScope, feed,
      follow: async (_bot, _cursor, signal, connected, receive) => {
        streams.push(receive);
        connected();
        receive({ event: "caught_up", data: null });
        if (streams.length === 1) return lagged.promise;
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    await first.receive(wait);
    expect(first.session().chatWait).toEqual(chatWait);
    // A lagged daemon ends the SSE response without an error frame.
    await act(async () => lagged.resolve());
    expect(first.session().connection).toBe("offline");
    expect(first.session().chatWait).toBeNull();
    await act(async () => first.session().reloadConversation());
    expect(first.session().connection).toBe("connected");
    await act(async () => streams[0]!(wait));
    expect(first.session().chatWait).toBeNull();
    await first.receive(wait);
    expect(first.session().chatWait).toEqual(chatWait);
    await act(async () => first.session().reloadConversation());
    await act(async () => streams[1]!(wait));
    expect(first.session().chatWait).toBeNull();
    await first.receive(wait);
    const next = await open(messageSnapshot([user]), { scope: newScope, feed });
    await first.receive(wait);
    expect(next.session().chatWait).toBeNull();
    await next.receive(wait);
    expect(next.session().chatWait).toEqual(chatWait);
    const other = await open({ ...messageSnapshot([user]), bot: { ...bot, id: "other" } }, { scope: newScope });
    await next.receive(wait);
    expect(other.session().chatWait).toBeNull();
  });
});

test("ChatWait updates under Reduced Motion leave reading position and focus alone", async () => {
  recordDaemonHealthProtocol(waitScope, 19);
  await withConversationRows(async (open, effects, viewport) => {
    await act(async () => setMotion("reduced"));
    const { receive } = await open(messageSnapshot([user, plain]), { scope: waitScope });
    const view = viewport();
    const scrollTo = scrollGeometry(view, { clientHeight: 200, scrollHeight: 800 });
    await act(async () => view.dispatchEvent(new window.WheelEvent("wheel", { bubbles: true, deltaY: -300 })));
    await scrollTo(300);
    const focus = spyOn(window.HTMLElement.prototype, "focus");
    try {
      await receive({ event: "chat_wait", data: chatWait });
      expect(view.textContent).toContain("hasn't started handling");
      await receive({ event: "chat_wait", data: { ...chatWait, messageCount: 2, latestMessageId: plain.id } });
      await receive({ event: "chat_wait", data: null });
      expect(view.scrollTop).toBe(300);
      expect(focus).not.toHaveBeenCalled();
      expect(effects).toHaveLength(0);
    } finally {
      focus.mockRestore();
    }
  });
});

test("ChatWait follows A/B/C across pending and paged rows without changing the bubbles or controls", async () => {
  recordDaemonHealthProtocol(waitScope, 19);
  await withConversationRows(async (open, effects, viewport) => {
    const third = { ...user, id: 14, text: "Also check the title." };
    const { receive } = await open({ ...messageSnapshot([]), hasEarlier: true,
      items: [{ kind: "message", position: "10", settled: true, message: reply }],
      unsettled: [user, plain].map((message, index) => ({ kind: "message", position: String(index + 1), settled: false,
        message, work: { messageId: message.id, status: "queued" } })),
    }, { scope: waitScope });
    const hints = () => viewport().querySelectorAll('[data-slot="message-footer"]');
    const bubbles = () => [...viewport().querySelectorAll('[aria-label="User message"] [data-slot="bubble"]')].map(node => node.outerHTML);
    const before = bubbles();
    expect(before).toHaveLength(2);
    expect(hints()).toHaveLength(0);
    const pair = { ...chatWait, messageCount: 2, latestMessageId: plain.id };
    await receive({ event: "chat_wait", data: pair });
    expect(hints()).toHaveLength(1);
    expect(hints()[0]?.closest('[role="group"]')?.textContent).toBe(`${plain.text}Proofreader hasn't started handling these messages yet`);
    expect(hints()[0]?.getAttribute("aria-live")).toBe("off");
    expect(bubbles()).toEqual(before);
    expect(viewport().querySelector("button, [role=switch]")).toBeNull();
    expect(effects).toHaveLength(0);
    await receive(messageFrame("22", "11", third, { messageId: third.id, status: "queued" }),
      { event: "chat_wait", data: { ...pair, latestMessageId: third.id, messageCount: 3 } });
    expect(hints()).toHaveLength(1);
    expect(hints()[0]?.closest('[role="group"]')?.textContent).toContain(third.text);
    await receive({ event: "chat_wait", data: null });
    expect(hints()).toHaveLength(0);
    await receive({ event: "chat_wait", data: { ...chatWait, oldestMessageId: third.id, latestMessageId: third.id } });
    expect(hints()[0]?.textContent).toBe("Proofreader hasn't started handling this message yet");
    await receive({ event: "chat_wait", data: null });
    expect(hints()).toHaveLength(0);
  });
});

test("only configured protocol 19 sessions show ChatWait, and a downgrade discards it", async () => {
  const snapshot = { ...messageSnapshot([user]), chatWait, nativeDesktopConsentPending: true,
    work: [{ messageId: user.id, status: "queued" as const }] };
  await withConversationSession(async open => {
    for (const version of [15, 16, 17, 18]) {
      const scope = { ...waitScope, connectionGeneration: String(version) };
      const restoreNative = installNativeFixture({ protocol: chatWaitProtocol, baseUrl: scope.expectedOrigin,
        bootstrap: { connectionGeneration: scope.connectionGeneration } });
      const health = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ ...daemonHealth, protocolVersion: version }));
      try {
        await probeDaemonProtocol(scope.expectedOrigin, { pairedScope: scope });
        expect(daemonHealthProtocol(scope)).toBe(version);
      } finally {
        health.mockRestore();
        restoreNative();
      }
      const { session, receive } = await open(snapshot, { scope });
      expect(session().waitingForUser).toBe(true);
      expect(session().chatWait).toBeNull();
      await receive({ event: "chat_wait", data: chatWait });
      expect(session().chatWait).toBeNull();
    }
    recordDaemonHealthProtocol(waitScope, 19);
    const blocked = await open({ ...snapshot, work: [{ messageId: user.id, status: "queued", reason: "provider_unconfigured" }] }, { scope: waitScope });
    expect(blocked.session().chatWait).toBeNull();
    const missing = await open(snapshot, { scope: waitScope, providerMissing: true });
    expect(missing.session().chatWait).toBeNull();
    const { session } = await open(snapshot, { scope: waitScope });
    expect(session().chatWait).toEqual(chatWait);
    await act(async () => recordDaemonHealthProtocol(waitScope, 18));
    expect(session().chatWait).toBeNull();
    await act(async () => recordDaemonHealthProtocol(waitScope, 19));
    expect(session().chatWait).toBeNull();
  });
});

test("ChatWait and message entrances share the stream's unnumbered catch-up boundary", async () => {
  recordDaemonHealthProtocol(waitScope, 19);
  await withConversationSession(async open => {
    const cleared = await open({ ...messageSnapshot([user]), chatWait }, {
      scope: waitScope,
      follow: async (_bot, _cursor, signal, connected, receive) => {
        connected();
        receive({ event: "chat_wait", data: null });
        receive({ event: "caught_up", data: null });
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    expect(cleared.session().chatWait).toBeNull();
    const { receive, session } = await open({ ...messageSnapshot([user]), chatWait }, {
      scope: waitScope,
      follow: async (_bot, _cursor, signal, connected) => {
        connected();
        await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
      },
    });
    expect(session().chatWait).toBeNull();
    const replayed = { ...chatWait, messageCount: 2, latestMessageId: plain.id };
    await receive(messageFrame("22", "2", plain), { event: "chat_wait", data: replayed });
    expect(session().chatWait).toBeNull();
    expect(session().timeline.at(-1)?.liveArrival).toBeUndefined();
    await receive({ event: "caught_up", data: null }, messageFrame("23", "3", reply));
    expect(session().chatWait).toEqual(replayed);
    expect(session().timeline.at(-1)?.liveArrival).toBe(true);
    await receive({ event: "chat_wait", data: null });
    expect(session().chatWait).toBeNull();
  });
});

test("the Conversation stream delivers unnumbered ChatWait and explicit clears around catch-up", async () => {
  const restoreNative = installNativeFixture({ protocol: chatWaitProtocol, baseUrl: daemonScope.expectedOrigin });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(
    `event: chat_wait\ndata: ${JSON.stringify(chatWait)}\n\nevent: caught_up\ndata: null\n\nevent: chat_wait\ndata: null\n\n`,
    { headers: { "content-type": "text/event-stream" } },
  ));
  try {
    const received: ConversationFrame[] = [];
    await followConversation(bot.id, "21", AbortSignal.timeout(1000), () => {}, frame => received.push(frame), daemonScope);
    expect(received).toEqual([
      { event: "chat_wait", data: chatWait }, { event: "caught_up", data: null }, { event: "chat_wait", data: null },
    ]);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("the live stream refreshes Activity Status and ignores an earlier turn's clear", async () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, {
    ...messageSnapshot([user]), activityStatus: { turnId: "previous", text: "Reading the draft" },
  });
  expect(feed.activityStatus?.text).toBe("Reading the draft");
  const restoreNative = installNativeFixture({ protocol, baseUrl: "https://daemon.example" });
  const frame = (event: string, data: unknown) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
  const step = { turnId: "current", kind: "reading", text: null } satisfies ConversationFeed["activityStatus"];
  const next = { ...step, text: "Checking references" };
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(
    frame("activity_status", null) + frame("caught_up", null) + frame("activity_status", step) +
    frame("activity_status", next) + frame("native_desktop_consent", true) +
    frame("activity_status", { turnId: "previous", text: null }) +
    "id: 22\n" + frame("committed", { turnId: next.turnId, interim: true, segment: 0, text: "Two references" }),
    { headers: { "content-type": "text/event-stream" } },
  ));
  try {
    const status: (ConversationFeed["activityStatus"] | "caught_up")[] = [];
    const feedback: string[] = [];
    await followConversation(bot.id, feed.cursor, AbortSignal.timeout(1000), () => {}, received => {
      if (received.event === "caught_up") status.push(received.event);
      if (!applyConversationFrame(feed, received)) return;
      if (received.event === "activity_status") {
        status.push(feed.activityStatus);
        expect(feed.cursor).toBe("21");
        if (feed.activityStatus) feedback.push(received.event);
      } else if (received.event === "committed") {
        feedback.push(received.event);
      }
    }, daemonScope);
    expect(status).toEqual([null, "caught_up", step, next]);
    expect(feedback).toEqual(["activity_status", "activity_status", "committed"]);
    expect(feed.activityStatus).toEqual(next);
    expect(feed.nativeDesktopConsentPending).toBe(true);
    expect(feed.cursor).toBe("22");
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("only a foreground commit clears an unsaved Turn notice", () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([user]));
  applyConversationFrame(feed, { event: "error", data: { code: "turn_result_unsaved", message: "Diagnostic" } });
  applyConversationFrame(feed, { id: "22", event: "committed", data: { turnId: "other", background: true } });
  expect(feed.cursor).toBe("22");
  expect(conversationMarkup(feed)).toContain(enProblems.turn_result_unsaved);
  applyConversationFrame(feed, { id: "23", event: "settled", data: { turnId: "other" } });
  expect(feed.cursor).toBe("23");
  expect(conversationMarkup(feed)).toContain(enProblems.turn_result_unsaved);
  applyConversationFrame(feed, { id: "24", event: "committed", data: { turnId: "current" } });
  expect(conversationMarkup(feed)).not.toContain(enProblems.turn_result_unsaved);
});

const day = 24 * 60 * 60 * 1000;
const cacheKey = { daemon: "https://daemon.example", bot: bot.id };

function timelineMessage(id: number): Extract<ConversationItem, { kind: "message" }> {
  return { position: String(id), kind: "message", settled: true, message: { id, role: "user", text: `Sample ${id}` } };
}

function timelineSnapshot(items: ConversationItem[], hasEarlier: boolean): ConversationSnapshot {
  return { ...messageSnapshot([]), items, hasEarlier };
}

function visibleMessages(session: Session): AgentMessage[] {
  return session.timeline.flatMap(part => part.kind === "message" ? [part.message] : []);
}

test("the Conversation refetches pages cached under protocol 6 and removes the old namespace", async () => {
  const store = memoryTimelineCacheStore();
  await new TimelineCache(store, () => 6).forBot(cacheKey).savePage("3", {
    items: [timelineMessage(1)], hasEarlier: false,
  });
  expect(await store.bots(`6:${cacheKey.daemon}`)).toEqual([cacheKey.bot]);

  const upgraded = new TimelineCache(store, () => protocol.version);
  const cache = upgraded.forBot(cacheKey);
  const history = timelineMessage(2);
  const latest = timelineMessage(3);
  await withConversationSession(async open => {
    const { session, scrollEarlier } = await open(timelineSnapshot([latest], true), {
      cache,
      timelinePage: async (_botId, before) => {
        expect(before).toBe("3");
        return { items: [history], hasEarlier: false };
      },
    });
    await scrollEarlier();
    expect(visibleMessages(session())).toEqual([history.message, latest.message]);
  });
  await upgraded.removeUnpairedDaemons(cacheKey.daemon);
  expect(await store.bots(`6:${cacheKey.daemon}`)).toEqual([]);
  expect(await cache.readBefore("3", 30)).toEqual({ items: [history], hasEarlier: false });
});

test("scrolling fills the first-to-fifth gap before showing cached history", async () => {
  let now = day;
  const cache = new TimelineCache(memoryTimelineCacheStore(), () => protocol.version, () => now).forBot(cacheKey);
  const history = Array.from({ length: 120 }, (_, index) => timelineMessage(index + 1));
  const oldest = history.slice(0, 30);
  const newest = history.slice(90);
  const requested: string[] = [];
  const firstPage = deferredResponse<ConversationTimelinePage>();
  const timelinePage: ConversationTransport["timelinePage"] = async (botId, before, limit) => {
    expect(botId).toBe(bot.id);
    expect(limit).toBe(30);
    requested.push(before);
    if (before === "91") return firstPage.request();
    if (before === "61") return { items: history.slice(30, 60), hasEarlier: true };
    throw new Error(`Unexpected page before ${before}`);
  };
  const expected = (from: number) => history.slice(from - 1).map(item => item.message);

  await withConversationSession(async open => {
    await open(timelineSnapshot(oldest, false), { cache });
    now = 5 * day;
    const snapshot = timelineSnapshot(newest, true);
    const { session, scrollEarlier } = await open(snapshot, { cache, timelinePage });
    expect(visibleMessages(session())).toEqual(expected(91));
    expect(requested).toEqual([]);

    await scrollEarlier();
    await firstPage.started;
    await scrollEarlier();
    expect(requested).toEqual(["91"]);
    expect(session().loadingEarlier).toBe(true);
    expect(visibleMessages(session())).toEqual(expected(91));
    await act(async () => { firstPage.resolve({ items: history.slice(60, 90), hasEarlier: true }); });
    expect(session().loadingEarlier).toBe(false);
    expect(visibleMessages(session())).toEqual(expected(61));
    await scrollEarlier();
    expect(requested).toEqual(["91", "61"]);
    expect(visibleMessages(session())).toEqual(expected(31));
    await scrollEarlier();
    expect(visibleMessages(session())).toEqual(expected(1));
    expect(requested).toEqual(["91", "61"]);

    const reopened = await open(snapshot, { cache, timelinePage });
    expect(visibleMessages(reopened.session())).toEqual(expected(91));
    for (const from of [61, 31, 1]) {
      await reopened.scrollEarlier();
      expect(visibleMessages(reopened.session())).toEqual(expected(from));
    }
    expect(requested).toEqual(["91", "61"]);
  });
});

test("Conversation history skips future item and card kinds while paging through their positions", async () => {
  const cache = new TimelineCache(memoryTimelineCacheStore(), () => protocol.version).forBot(cacheKey);
  const future = (position: string) => ({ kind: "future_item", position, settled: true });
  const futureCard = { kind: "future_card", id: "future" } as unknown as NonNullable<AgentMessage["cards"]>[number];
  const mixed: AgentMessage = { ...question, cards: [futureCard, card] };
  const snapshot = {
    ...messageSnapshot([]), hasEarlier: true,
    items: [future("9"), { ...timelineMessage(10), message: mixed }],
    unsettled: [{ ...future("1"), settled: false }],
  } satisfies WireConversationSnapshot;
  const requested: string[] = [];
  const timelinePage: ConversationTransport["timelinePage"] = async (_bot, before) => {
    requested.push(before);
    if (before === "9") return { items: [future("6")], hasEarlier: true };
    expect(before).toBe("6");
    return { items: [timelineMessage(2)], hasEarlier: false };
  };

  await withConversationSession(async open => {
    const active = await open(snapshot, { cache, timelinePage });
    expect(visibleMessages(active.session())).toEqual([question]);
    await active.receive({ id: "22", event: "item", data: future("11") });
    await active.receive({ id: "22", event: "item", data: timelineMessage(11) });
    await active.receive({ id: "23", event: "item", data: { ...timelineMessage(12), message: { ...mixed, id: 12 } } });
    expect(visibleMessages(active.session())).toEqual([question, { ...question, id: 12 }]);
    await active.scrollEarlier();
    expect(visibleMessages(active.session())).toEqual([question, { ...question, id: 12 }]);
    await active.scrollEarlier();
    expect(visibleMessages(active.session()).map(({ id }) => id)).toEqual([2, 10, 12]);
    expect(active.session().error).toBeUndefined();
    expect(requested).toEqual(["9", "6"]);

    expect(await cache.readBefore("12", 1)).toEqual({ items: [future("11")], hasEarlier: true });
    const reopened = await open({
      ...snapshot, cursor: "23", items: [...snapshot.items, future("11"), { ...timelineMessage(12), message: { ...mixed, id: 12 } }],
    }, { cache, timelinePage });
    await reopened.scrollEarlier();
    expect(visibleMessages(reopened.session()).map(({ id }) => id)).toEqual([2, 10, 12]);
    expect(reopened.session().error).toBeUndefined();
    expect(requested).toEqual(["9", "6"]);
  });
});

test.each(["snapshot", "earlier page"])("revisiting a Bot waits for the search target in the fresh %s", async source => {
  const feed = createConversationFeed();
  const target = timelineMessage(31);
  reconcileConversationSnapshot(feed, timelineSnapshot([target], true));
  const snapshot = deferredResponse();
  const page = deferredResponse<ConversationTimelinePage>();
  const requested: string[] = [];
  const latest = timelineMessage(91);
  const fresh = timelineSnapshot(source === "snapshot" ? [target, latest] : [latest], true);
  const anchors: Session["targetAnchor"][] = [];
  await withConversationSession(async open => {
    const { session } = await open(fresh, {
      feed, target: { messageId: "31" }, waitForSnapshot: snapshot.request,
      timelinePage: async (_bot, before) => {
        requested.push(before);
        return page.request();
      },
    });
    await snapshot.started;
    expect(visibleMessages(session())).toEqual([target.message]);
    expect(anchors).not.toContain("31");
    expect(requested).toEqual([]);

    await act(async () => snapshot.resolve());
    expect(session().connection).toBe("connected");
    if (source === "earlier page") {
      await page.started;
      expect(visibleMessages(session())).toEqual([latest.message]);
      expect(anchors).not.toContain("31");
      await act(async () => page.resolve({ items: [target], hasEarlier: true }));
    }
    expect(requested).toEqual(source === "snapshot" ? [] : ["91"]);
    expect(visibleMessages(session())).toEqual([target.message, latest.message]);
    expect(session().targetAnchor).toBe("31");
  }, session => { anchors.push(session.targetAnchor); return null; });
});

test("a search result loads older pages only until its message is visible", async () => {
  const requested: string[] = [];
  await withConversationSession(async open => {
    const { session } = await open(timelineSnapshot([timelineMessage(91)], true), {
      target: { messageId: "31" },
      timelinePage: async (_botId, before) => {
        requested.push(before);
        if (before !== "91" && before !== "61") throw new Error("Paged past the search result");
        return { items: [timelineMessage(Number(before) - 30)], hasEarlier: true };
      },
    });
    expect(requested).toEqual(["91", "61"]);
    expect(session().targetAnchor).toBe("31");
  });
});

test("a Credential Request target pages past the gap into cached history and stops at the request", async () => {
  const cache = new TimelineCache(memoryTimelineCacheStore(), () => protocol.version).forBot(cacheKey);
  const request: CredentialRequest = {
    id: "capture", bot: bot.id, status: "declined", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  };
  const targetItem = { position: "30", kind: "credential_request", credentialRequest: request, settled: true } as const;
  await cache.savePage("61", { items: [targetItem], hasEarlier: true });
  const requested: string[] = [];
  await withConversationSession(async open => {
    const { session } = await open(timelineSnapshot([timelineMessage(91)], true), {
      cache,
      target: { messageId: `credential-request-${request.id}` },
      timelinePage: async (_botId, before) => {
        requested.push(before);
        return { items: [timelineMessage(61)], hasEarlier: true };
      },
    });
    expect(requested).toEqual(["91"]);
    expect(session().targetAnchor).toBe(`credential-request-${request.id}`);
  });
});

test("live Timeline items extend cache coverage, expired items refetch, and a lower position discards history", async () => {
  let now = day;
  const cacheStore = new TimelineCache(memoryTimelineCacheStore(), () => protocol.version, () => now);
  const cache = cacheStore.forBot(cacheKey);
  const [first, oldestCached, recent, live, latest] = [
    timelineMessage(2), timelineMessage(7), timelineMessage(9), timelineMessage(12), timelineMessage(13),
  ] as const;
  const requested: string[] = [];

  await withConversationSession(async open => {
    await open(timelineSnapshot([oldestCached], true), { cache });
    now += 7 * day;
    const active = await open(timelineSnapshot([first, oldestCached, recent], false), { cache });
    await active.receive(itemFrame("22", live));
    await cacheStore.cleanup(cacheKey.daemon);
    expect(await cache.readBefore("13", 30)).toEqual({ items: [first, oldestCached, recent, live], hasEarlier: false });

    now++;
    await cacheStore.cleanup(cacheKey.daemon);
    const current = await open(timelineSnapshot([latest], true), {
      cache,
      timelinePage: async (_botId, before) => {
        requested.push(before);
        return { items: [first, oldestCached], hasEarlier: false };
      },
    });
    await current.scrollEarlier();
    expect(visibleMessages(current.session()).map(({ id }) => id)).toEqual([9, 12, 13]);
    expect(requested).toEqual([]);
    await current.scrollEarlier();
    expect(visibleMessages(current.session()).map(({ id }) => id)).toEqual([2, 7, 9, 12, 13]);
    expect(requested).toEqual(["9"]);

    const restoredLatest = { ...recent, message: { ...recent.message, text: "Restored sample" } };
    const restoredFirst = { ...first, message: { ...first.message, text: "Restored first sample" } };
    const restored = await open(timelineSnapshot([restoredLatest], true), {
      cache,
      timelinePage: async (_botId, before) => {
        requested.push(before);
        return { items: [restoredFirst], hasEarlier: false };
      },
    });
    await restored.scrollEarlier();
    expect(visibleMessages(restored.session())).toEqual([restoredFirst.message, restoredLatest.message]);
    expect(requested).toEqual(["9", "9"]);
    expect(await cache.readBefore("14", 30)).toBeUndefined();
    expect(await cache.readBefore("10", 30)).toEqual({ items: [restoredFirst, restoredLatest], hasEarlier: false });
  });
});

const sendDraft: ConversationTransport["send"] = (id, text, selected, attempt) => agentDaemon.send(id, text, selected, daemonScope, attempt);

function chatReceipt(file: File) {
  return { asset_id: crypto.randomUUID(), filename: file.name, document_id: null, byte_size: file.size, media_type: "text/markdown" };
}

test("a failed second upload releases the partial stage and retries with the original upload keys", async () => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const files = [new File(["# Summary"], "notes.md"), new File(["# Detail"], "details.md")];
  const first = chatReceipt(files[0]!);
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValueOnce(first)
    .mockRejectedValueOnce(new DaemonError(undefined, { code: "shell_daemon_unreachable" }))
    .mockImplementation(async (_, file) => chatReceipt(file));
  const cancel = spyOn(agentDaemon, "cancelUpload").mockResolvedValue(null);
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      await act(async () => { session().setDraft("Compare"); session().attach(files); });
      await act(async () => session().send());
      expect(session().draft).toBe("Compare");
      expect(session().attachments).toEqual(files);
      expect(fetcher).not.toHaveBeenCalled();
      expect(cancel).toHaveBeenCalledWith(bot.id, first.asset_id, undefined, daemonScope);
      await act(async () => session().send());
      const keys = upload.mock.calls.map(([, , , key]) => key);
      expect(keys).toEqual([expect.any(String), expect.any(String), keys[0], keys[1]]);
      expect(keys[0]).not.toBe(keys[1]);
      expect(fetcher).toHaveBeenCalledTimes(1);
    });
    expect(cancel).toHaveBeenCalledTimes(1);
  } finally {
    fetcher.mockRestore();
    cancel.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test.each([422, 504])("a composer retry after HTTP %d keeps the request and staged references without another upload", async status => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const file = new File(["source"], "source.md");
  const receipt = chatReceipt(file);
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValue(receipt);
  const cancel = spyOn(agentDaemon, "cancelUpload").mockResolvedValue(null);
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (_input: string | URL | Request) => new Response(null, { status })) as typeof fetch);
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      const text = "What changed in this version?";
      await act(async () => { session().setDraft(text); session().attach([file]); });
      await act(async () => session().send());
      expect(session().draft).toBe(text);
      expect(session().attachments).toEqual([file]);
      expect(cancel).not.toHaveBeenCalled();
      // A rejected drop leaves the previous selection and its retry identity intact.
      await act(async () => session().attach(Array(8).fill(file)));
      expect(session().error).toMatchObject({ code: "attachment_count_exceeded" });
      fetcher.mockResolvedValue(new Response(null, { status: 204 }));
      await act(async () => session().send());
      expect(upload).toHaveBeenCalledTimes(1);
      const bodies = fetcher.mock.calls.map(([, options]) => String(options?.body));
      expect(bodies).toHaveLength(status === 504 ? 4 : 2);
      expect(new Set(bodies).size).toBe(1);
      expect(JSON.parse(bodies[0]!)).toEqual({ text, requestId: expect.any(String), attachments: [{ type: "reference", id: receipt.asset_id }] });
      expect(session().draft).toBe("");
      expect(session().attachments).toEqual([]);
    });
    expect(cancel).not.toHaveBeenCalled();
  } finally {
    fetcher.mockRestore();
    cancel.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test.each([
  { initial: 422, result: 204 },
  { initial: 422, result: 404 },
  { initial: 504, result: 204 },
])("retry after HTTP $initial and a restart resolves a swept stage once with the same keys (then HTTP $result)", async ({ initial, result }) => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const file = new File(["source"], "source.md");
  const old = chatReceipt(file);
  const fresh = chatReceipt(file);
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValueOnce(old).mockResolvedValue(fresh);
  const missing = () => Response.json({ code: "attachment_not_found", field: "attachments", message: "Missing stage" }, { status: 404 });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: initial }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      await act(async () => { session().setDraft("Recover"); session().attach([file]); });
      await act(async () => session().send());
      expect(session().draft).toBe("Recover");
      expect(upload).toHaveBeenCalledTimes(1);
      fetcher.mockResolvedValueOnce(missing()).mockResolvedValue(result === 404 ? missing() : new Response(null, { status: result }));
      await act(async () => session().send());
      expect(upload).toHaveBeenCalledTimes(2);
      expect(upload.mock.calls[0]![3]).toBe(upload.mock.calls[1]![3]);
      const posts = fetcher.mock.calls.map(([, options]) => JSON.parse(String(options?.body)));
      const originalPosts = initial === 504 ? 3 : 1;
      expect(posts.map(post => post.attachments[0].id)).toEqual([...Array(originalPosts + 1).fill(old.asset_id), fresh.asset_id]);
      expect(new Set(posts.map(post => post.requestId)).size).toBe(1);
      expect(session().draft).toBe(result === 404 ? "Recover" : "");
    });
  } finally {
    fetcher.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test.each([422, 500])("removing a file after HTTP %d cancels only a definitely rejected stage", async status => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const file = new File(["changed"], "draft.md");
  const receipt = chatReceipt(file);
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValue(receipt);
  const cancel = spyOn(agentDaemon, "cancelUpload").mockResolvedValue(null);
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(null, { status }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      await act(async () => { session().setDraft("Compare"); session().attach([file]); });
      await act(async () => session().send());
      await act(async () => session().removeAttachment(0));
      await act(async () => session().send());
      const [first, edited] = fetcher.mock.calls.map(([, options]) => JSON.parse(String(options?.body)));
      expect(edited).toEqual({ text: first.text, requestId: expect.any(String) });
      expect(edited.requestId).not.toBe(first.requestId);
    });
    expect(cancel.mock.calls).toEqual(status === 422 ? [[bot.id, receipt.asset_id, undefined, daemonScope]] : []);
  } finally {
    fetcher.mockRestore();
    cancel.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test.each(["cancel", "bot", "connection"])("%s during upload releases both known and late stages without sending to another Conversation", async change => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const feed = createConversationFeed();
  const files = [new File(["# Summary"], "notes.md"), new File(["# Detail"], "details.md")];
  const first = chatReceipt(files[0]!);
  const second = chatReceipt(files[1]!);
  const late = Promise.withResolvers<typeof second>();
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValueOnce(first).mockReturnValueOnce(late.promise);
  const cancel = spyOn(agentDaemon, "cancelUpload").mockResolvedValue(null);
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft, feed });
      await act(async () => { session().setDraft("Private notes"); session().attach(files); });
      let sending!: Promise<void>;
      await act(async () => { sending = session().send(); });
      const signal = upload.mock.calls[1]![4];
      if (change === "cancel") {
        await act(async () => session().cancelSend());
        expect(session().draft).toBe("Private notes");
        expect(session().attachments).toEqual(files);
      } else {
        if (change === "bot") await open({ ...messageSnapshot([]), bot: { ...bot, id: "other" } }, { feed });
        else await open(messageSnapshot([]), { feed, scope: { ...daemonScope, connectionGeneration: "1" } });
        expect(session().draft).toBe("");
        expect(session().attachments).toEqual([]);
        await act(async () => session().setDraft("Different context"));
      }
      expect(signal.aborted).toBe(true);
      expect(cancel.mock.calls).toEqual([[bot.id, first.asset_id, undefined, daemonScope]]);
      await act(async () => { late.resolve(second); await sending; });
      expect(session().draft).toBe(change === "cancel" ? "Private notes" : "Different context");
      expect(session().submitting).toBe(false);
      expect(fetcher).not.toHaveBeenCalled();
      expect(cancel.mock.calls).toEqual([first, second].map(receipt => [bot.id, receipt.asset_id, undefined, daemonScope]));
    });
  } finally {
    late.resolve(second);
    fetcher.mockRestore();
    cancel.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test.each(["uploaded", "historical"])("cancelling a pending %s reference POST retains its identity and ignores a late acknowledgement", async kind => {
  const restore = installNativeFixture({ protocol, baseUrl: cacheKey.daemon });
  const file = new File(["# Draft"], "notes.md");
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValue(chatReceipt(file));
  const cancel = spyOn(agentDaemon, "cancelUpload").mockResolvedValue(null);
  const late = Promise.withResolvers<Response>();
  const fetcher = spyOn(globalThis, "fetch").mockReturnValueOnce(late.promise).mockResolvedValueOnce(new Response(null, { status: 204 }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      const item = kind === "uploaded" ? file : { id: crypto.randomUUID(), name: file.name, mediaType: "text/markdown", available: true };
      await act(async () => { session().setDraft("Review"); session().attach([item]); });
      let sending!: Promise<void>;
      await act(async () => { sending = session().send(); });
      await act(async () => session().cancelSend());
      expect(session().error).toMatchObject({ code: "desktop_message_send_unconfirmed" });
      expect(session().draft).toBe("Review");
      expect(fetcher.mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
      await act(async () => session().send());
      expect(fetcher.mock.calls[1]?.[1]?.body).toBe(fetcher.mock.calls[0]?.[1]?.body);
      await act(async () => session().setDraft("Next request"));
      await act(async () => { late.resolve(new Response(null, { status: 204 })); await sending; });
      expect(session().draft).toBe("Next request");
      expect(upload).toHaveBeenCalledTimes(kind === "uploaded" ? 1 : 0);
    });
    expect(cancel).not.toHaveBeenCalled();
  } finally {
    late.resolve(new Response(null, { status: 204 }));
    fetcher.mockRestore();
    cancel.mockRestore();
    upload.mockRestore();
    restore();
  }
});

test("a message send retries the same requestId and restores the draft after rejection", async () => {
  const restoreNative = installNativeFixture({
    protocol, baseUrl: cacheKey.daemon,
  });
  const fetcher = spyOn(globalThis, "fetch")
    .mockRejectedValue(new Error("Unexpected additional message send"))
    .mockRejectedValueOnce(new TypeError("Connection lost"))
    .mockResolvedValueOnce(Response.json({ message: "The message was rejected." }, { status: 422 }));
  try {
    await withConversationSession(async open => {
      const { session } = await open(messageSnapshot([]), { send: sendDraft });
      const draft = "Check the draft before publishing.";
      await act(async () => { session().setDraft(draft); });
      await act(async () => session().send());
      expect(session().draft).toBe(draft);
      expect(session().error).toMatchObject({ code: "shell_daemon_response_invalid" });
      expect(session().composerDisabled).toBe(false);
      expect(fetcher).toHaveBeenCalledTimes(2);
      const bodies = fetcher.mock.calls.map(([url, options]) => {
        expect(url).toBe(`${cacheKey.daemon}/bots/${bot.id}/messages`);
        expect(options?.method).toBe("POST");
        return String(options?.body);
      });
      expect(JSON.parse(bodies[0]!)).toEqual({ text: draft, requestId: expect.stringMatching(/^[a-f\d-]{36}$/) });
      expect(bodies[1]).toBe(bodies[0]);
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("Conversation Sync stops the original subscription when its connection changes", async () => {
  const controller = new AbortController();
  const problems: unknown[] = [];
  let attempts = 0;
  await syncConversations(async () => {
    if (++attempts === 1) throw new DaemonError(undefined, { code: "desktop_connection_changed" });
    controller.abort();
  }, controller.signal, { onProblem: problem => problems.push(problem), reconnectDelayMs: 0 });
  expect(attempts).toBe(1);
  expect(problems).toEqual([]);
});

test("Conversation Sync reports a terminal storage problem from the live stream", async () => {
  const baseUrl = "https://storage-problem.example";
  const restoreNative = installNativeFixture({ protocol, baseUrl });
  const problem = { code: "storage_failed", message: "English operator diagnostic" };
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json(daemonHealth))
    .mockResolvedValueOnce(new Response(`event: caught_up\ndata: null\n\nevent: error\ndata: ${JSON.stringify(problem)}\n\n`, {
      headers: { "content-type": "text/event-stream" },
    }));
  const controller = new AbortController();
  const received: unknown[] = [];
  try {
    await syncConversations(
      (signal, receive) => followConversationSync({ expectedOrigin: baseUrl, connectionGeneration: "0" }, signal, receive),
      AbortSignal.any([controller.signal, AbortSignal.timeout(1000)]),
      { onProblem: reported => { received.push(reported); if (reported) controller.abort(); } },
    );
    expect(received).toEqual([undefined, problem]);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("an older Timeline page uses the oldest loaded position and promotes pending items once", async () => {
  const feed = createConversationFeed();
  const snapshot = messageSnapshot([reply]);
  const recent: CredentialRequest = {
    id: "recent-request", bot: bot.id, status: "declined", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  };
  snapshot.items[0]!.position = "9007199254740994";
  snapshot.items.unshift({ kind: "credential_request", position: "9007199254740993", settled: true, credentialRequest: recent });
  snapshot.hasEarlier = true;
  const request: CredentialRequest = { ...recent, id: "older-request", status: "pending" };
  snapshot.unsettled = [{ kind: "credential_request", position: "2", settled: false, credentialRequest: request }];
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
  const closed = { ...request, status: "stale" } as const;
  applyConversationFrame(feed, itemFrame("22", { kind: "credential_request", position: "2", settled: true, credentialRequest: closed }));
  page.resolve({ items: [snapshot.unsettled[0]!], hasEarlier: false });
  await loading;
  await loadEarlierTimelinePage(feed, fetchPage);

  expect(requests).toBe(1);
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(selectConversationTimeline(feed)).toEqual([
    { kind: "credential_request", request: closed },
    { kind: "credential_request", request: recent },
    { kind: "message", message: reply },
  ]);
});

test.each([...botCardVectors, ...functionVectors, { ...botCardVectors[0]!, name: "staged surface" },
  { ...botCardVectors.find(vector => vector.name === "templated item action")!, name: "per-item list drafts" },
  { ...botCardVectors.find(vector => vector.name === "templated item action")!, name: "reordered metrics" },
  { ...botCardVectors.find(vector => vector.name === "independent actions")!, name: "withdrawn actions" },
  { ...botCardVectors.find(vector => vector.name === "independent forms")!, name: "local draft recovery" },
  { ...botCardVectors.find(vector => vector.name === "independent forms")!, name: "draft invalidation" },
  { ...botCardVectors.find(vector => vector.name === "independent forms")!, name: "draft submission during navigation" },
  { ...botCardVectors.find(vector => vector.name === "independent forms")!, name: "repeatable submission after restart" },
  { ...botCardVectors.find(vector => vector.name === "batch form")!, name: "dynamic draft labels" },
  { ...botCardVectors.find(vector => vector.name === "batch form")!, name: "localized functions" },
  { ...botCardVectors.find(vector => vector.name === "batch form")!, name: "localized slider edits" },
  { ...botCardVectors.find(vector => vector.name === "batch form")!, name: "accessible form" }])("Bot Card catalog classifies $name in the Conversation", async vector => {
  // Register A2UI's custom elements in the same realm as HTMLElement at SDK import.
  const browser = document.defaultView as unknown as Window;
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const container = element as unknown as HTMLElement;
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const originalWindow = environment.window;
  let resizeCard: ((height: number) => void) | undefined;
  const browserGlobals = {
    ...(vector.name === "withdrawn actions" && { ResizeObserver: class {
      constructor(private readonly notify: (entries: { contentRect: { height: number } }[]) => void) {}
      observe() { resizeCard = height => this.notify([{ contentRect: { height } }]); }
      disconnect() { resizeCard = undefined; }
    } }),
    customElements: browser.customElements,
    MutationObserver: browser.MutationObserver,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
  };
  const originalGlobals = Object.fromEntries(Object.keys(browserGlobals).map(key => [key, Reflect.get(environment, key)]));
  const originalAct = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.window = browser as unknown as typeof window;
  Object.assign(environment, browserGlobals);
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(container);
  const opened: string[] = [];
  const restoreNative = installNativeFixture({
    protocol, baseUrl: daemonScope.expectedOrigin,
    handlers: { open_browser: ({ value }) => { opened.push(String(value)); } },
  });
  try {
    const { summary, components, data } = vector.card;
    const surfaceId = `fixture-${vector.name.replaceAll(" ", "-")}`;
    const dataModel = { ...data, largeNumber: 1e20, padding: "" };
    let displayComponents = components.map(({ id, component, properties }) => ({ id, component, ...properties,
      ...(Object.hasOwn(extension.components, component) && { "@catalogId": extension.catalogId }),
    }));
    if (vector.name === "batch form" || vector.name === "accessible form") {
      displayComponents = displayComponents.map(component => component.id === "root"
        ? { ...component, children: ["details", "notify", "items", "priority", "date", "confirm", "cancel"] } : component);
      displayComponents.push(
        { id: "details", component: "Tabs", tabs: [{ title: "Note tab", child: "note" }, { title: "Other tab", child: "info" }] },
        { id: "info", component: "Text", text: "More details" },
      );
    }
    if (vector.name === "comparison tabs") {
      for (const component of displayComponents) {
        if (component.id === "chart") Object.assign(component, { "@accessibility": { label: "Seats per plan" } });
        if (component.id === "status") Object.assign(component, { "@accessibility": { hidden: true } });
      }
    }
    if ("submission" in vector && vector.submission) {
      for (const component of displayComponents) {
        if (component.id === "emails") Object.assign(component, { "@accessibility": { label: "Inbox" } });
        if (component.id === "note") Object.assign(component, { "@accessibility": { label: { "@path": "subject" } } });
        if (component.id === "archive") Object.assign(component, { "@accessibility": { label: "Archive message" } });
      }
    }
    if (vector.name === "accessible form") {
      const labels: Record<string, string> = {
        details: "Order details", note: "Order note", notify: "Send notification", items: "Parts",
        priority: "Urgency", date: "Delivery date", confirm: "Confirm order",
      };
      for (const component of displayComponents) {
        const label = labels[component.id];
        if (label) Object.assign(component, { "@accessibility": { label, description: `Help for ${label}` } });
        if (component.id === "date") Object.assign(component, { "@checks": [{
          condition: { "@call": "required", args: { value: { "@path": "/form/note" } } }, message: "Add a note for delivery.",
        }] });
      }
    }
    const displayCard: BotCardPart = {
      kind: "bot_card", id: surfaceId, summary, catalogVersion: 1, revision: 1,
      ...("responses" in vector.card && vector.card.responses && { responses: vector.card.responses as NonNullable<BotCardPart["responses"]> }),
      messages: [
        { version: "1.0", createSurface: { surfaceId, catalogId: "https://metheus.app/bot-card/v1" } },
        { version: "1.0", updateComponents: { surfaceId, components: displayComponents } },
        { version: "1.0", updateDataModel: { surfaceId, path: "/", value: dataModel } },
      ],
    };
    if (vector.name === "bounded storage report") {
      const components = displayCard.messages[1]!.updateComponents!.components;
      components[0]!.children = ["limit", "count", "status", "trend", "quota", "backup"];
      components.push({ id: "count", component: "Metric", label: "Count", value: 2, "@catalogId": extension.catalogId });
    }
    if (vector.name === "reordered metrics") {
      const components = displayCard.messages[1]!.updateComponents!.components;
      components.find(component => component.id === "email")!.children = ["subject", "note", "archive", "score"];
      components.push({ id: "score", component: "Metric", label: "Score", value: { "@path": "score" }, "@catalogId": extension.catalogId });
      const data = displayCard.messages[2]!.updateDataModel!.value as Record<string, object[]>;
      data["mail/items"] = data["mail/items"]!.map((row, index) => ({ ...row, score: index + 1 }));
    }
    if (vector.name === "per-item list drafts") {
      displayCard.responses = displayCard.responses!.map(rule => rule.componentId === "archive"
        ? { ...rule, lifetime: "single_use_per_item", blocking: false }
        : { ...rule, groupId: "finish", blocking: false });
    }
    if (vector.name === "staged surface") {
      displayCard.id = stagedSurface[0]!.createSurface!.surfaceId;
      displayCard.messages = structuredClone(stagedSurface) as BotCardPart["messages"];
    }
    const message: AgentMessage = {
      ...reply, text: "", cards: vector.name === "display summary" ? [displayCard, card] : [displayCard],
    };
    if (vector.name === "display summary") {
      // The stored JSON uses scientific notation for this number. JS expands it after sync.
      const stored = JSON.stringify(displayCard).replace("100000000000000000000", "1e+20");
      dataModel.padding = "x".repeat(64 * 1024 - stored.length);
    }
    let feed = createConversationFeed({ scope: daemonScope, botId: bot.id });
    reconcileConversationSnapshot(feed, messageSnapshot([message]));
    let receipt = Promise.withResolvers<AgentMessage>();
    const submitted: CardResponseRequest[] = [];
    const render = async (scope = daemonScope, botId = bot.id, language = "en") => {
      const children = createElement(Fragment, null, selectConversationTimeline(feed).map(part => {
        if (part.kind !== "message") return null;
        return createElement(ConversationMessage, { key: part.message.id, message: part.message },
          part.cards?.map(({ card, messageId, outcome, decisions }) => card.kind !== "question" && createElement(BotCard, {
            key: card.id, card, messageId, outcome, decisions, disabled: false, scope, botId,
            ...(vector.name === "response buttons" && { reportError: (id: string) => agentDaemon.reportCardError(bot.id, id, daemonScope) }),
            respond: (input, onAccepted) => submitCardResponse(feed, input, request => { submitted.push(request); return receipt.promise; }, onAccepted),
          })));
      }));
      const content = ["bounded storage report", "build table"].includes(vector.name) ? createElement(MotionProvider, { children }) : children;
      await act(async () => root.render(inLanguage(content, language)));
      return container.querySelector(`[aria-label="${summary}"]`);
    };
    const before = await render();
    if (vector.error) {
      expect(opened).toEqual([]);
      expect(submitted).toEqual([]);
      expect(container.textContent).toContain("Content unavailable");
      expect(container.querySelector("button, input, a, img, script, svg")).toBeNull();
      return;
    }
    if (vector.name === "inert code and icon path") {
      expect(before?.querySelector("code")?.textContent).toBe("<script>inert()</script>");
      expect(before?.querySelector("script")).toBeNull();
      expect(before?.querySelector("svg path")?.getAttribute("d")).toBe("M3 12l6 6L21 6Z");
      return;
    }
    expect(before).not.toBeNull();
    // The shared vectors above always exercise classification and mounting. Only
    // named interaction scenarios need additional steps in this renderer fixture.
    const scenarios = new Map<string, () => Promise<void>>([
      ["staged surface", checkStagedSurface],
      ["accessible form", checkAccessibleForm],
      ["localized functions", checkLocalizedFunctions],
      ["localized slider edits", checkSliderEdits],
      ["dynamic draft labels", checkDraftLabels],
      ["draft submission during navigation", checkNavigationDuringSubmission],
      ["repeatable submission after restart", checkRepeatRestart],
      ["draft invalidation", checkDraftInvalidation],
      ["local draft recovery", checkLocalRecovery],
      ["independent forms", checkIndependentForms],
      ["withdrawn actions", checkWithdrawal],
      ["independent actions", checkIndependentActions],
      ["chart only", checkChart],
      ["bounded storage report", checkStorageReport],
      ["per-item list drafts", checkItemDrafts],
      ["reordered metrics", checkReorderedMetrics],
      ["empty templated list", checkEmptyList],
      ["local list functions", checkListFunctions],
      ["batch form", checkBatchForm],
      ["response buttons", checkButtons],
      ["link only", checkButtons],
      ["empty table", checkEmptyTable],
      ["build row decisions", checkBuildDecisions],
      ["build table", checkBuildTable],
      ["comparison tabs", checkComparisonTabs],
      ["refused image host", checkRefusedImage],
      ["display summary", checkDisplaySummary],
    ]);
    const scenario = scenarios.get(vector.name);
    if (scenario) return await scenario();

    async function checkStagedSurface() {
      expect(before?.textContent).toBe("Build AtlasReady");
      const status = before!.querySelector('[aria-label="Build status"]');
      expect(status?.getAttribute("aria-description")).toBe("Atlas");
      expect(status?.getAttribute("aria-live")).toBe("polite");
      expect(status?.getAttribute("aria-hidden")).toBe("false");
      reconcileConversationSnapshot(feed, messageSnapshot([structuredClone(message)]));
      expect((await render())?.textContent).toBe("Build AtlasReady");
      for (const catalog of ["https://unknown.example", "https://metheus.app/bot-card/v1"]) {
        const wrong = structuredClone(displayCard);
        wrong.messages[1]!.updateComponents!.components[1]!["@catalogId"] = catalog;
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [wrong] }]));
        await render();
        expect(container.textContent).toContain("Content unavailable");
      }
      const invalidHidden = structuredClone(displayCard);
      invalidHidden.messages[1]!.updateComponents!.components[1]!["@accessibility"] = {
        hidden: { "@call": "formatString", args: { value: "no" } },
      };
      const missingValue = structuredClone(displayCard);
      Reflect.deleteProperty(missingValue.messages[3]!.updateDataModel!, "value");
      const fullModel = structuredClone(displayCard);
      fullModel.messages[0]!.createSurface!.sendDataModel = true;
      const replaced = structuredClone(displayCard);
      replaced.messages[0]!.createSurface!.components![1]!.text = { "@call": "formatString", args: { value: "${openUrl()}" } };
      for (const invalid of [invalidHidden, missingValue, fullModel, replaced, { ...displayCard, id: "wrong" }]) {
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [invalid] }]));
        await render();
        expect(container.textContent).toContain("Content unavailable");
      }
      return;
    }
    async function checkAccessibleForm() {
      const named = (selector: string, label: string) => {
        const target = before!.querySelector<HTMLElement>(selector)!;
        expect(target.getAttribute("aria-label")).toBe(label);
        return target;
      };
      named('[role="tablist"]', "Order details");
      const note = named('input[value="Quarterly review"]', "Order note") as HTMLInputElement;
      named('[role="checkbox"]', "Send notification");
      named("fieldset", "Parts");
      named('input[type="range"]', "Urgency");
      const date = named('input[type="date"]', "Delivery date");
      const confirm = named('button[aria-label="Confirm order"]', "Confirm order");
      expect(confirm.textContent).toBe("Confirm all");
      const description = (target: HTMLElement) => target.getAttribute("aria-describedby")?.split(" ")
        .map(id => container.ownerDocument.getElementById(id)?.textContent).join(" ");
      expect(description(date)).toContain("March 15, 2027");
      expect(description(date)).toContain("Help for Delivery date");
      expect(description(confirm)).toContain("Help for Confirm order");
      expect(description(confirm)).toContain("Confirm all");
      expect(description(confirm)).toContain("kept in the Conversation");
      note.focus();
      const writeNote = async (text: string) => act(async () => {
        note.value = text;
        note.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await writeNote("");
      expect(container.ownerDocument.activeElement).toBe(note);
      expect(description(note)).toContain("Enter a note.");
      expect(description(date)).toContain("Add a note for delivery.");
      expect(description(date)).toContain("March 15, 2027");
      expect(description(confirm)).toContain("Enter a note using letters and spaces.");
      expect(description(confirm)).toContain("kept in the Conversation");
      await writeNote("Restored");
      expect(container.ownerDocument.activeElement).toBe(note);
      for (const control of [note, date, confirm]) {
        expect(control.getAttribute("aria-invalid"), `${control.getAttribute("aria-label")} ${description(control)}`).not.toBe("true");
        expect(description(control)).not.toContain("a note");
      }
      expect(submitted).toHaveLength(0);
      return;
    }
    async function checkLocalizedFunctions() {
      const revised = structuredClone(displayCard);
      const components = revised.messages[1]!.updateComponents!.components;
      const children = components.find(component => component.id === "root")!.children as string[];
      children.push("month", "count");
      components.push(
        { id: "month", component: "Text", text: { "@call": "formatDate", args: { value: "2027-03-15T12:00:00Z", format: "MMMM" } } },
        // The SDK gives exact 0/1/2 forms priority. -1 exercises locale plural rules.
        { id: "count", component: "Text", text: { "@call": "pluralize", args: { value: -1, one: "Singular", other: "Other" } } },
      );
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [revised] }]));
      await render();
      expect(container.textContent).toContain("March");
      expect(container.textContent).toContain("Singular");
      const note = container.querySelector("input")!;
      await act(async () => {
        note.focus();
        note.value = "Draft for later";
        note.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await render(daemonScope, bot.id, "ja");
      expect(container.textContent).not.toContain("March");
      expect(container.textContent).toContain("3月");
      expect(container.textContent).toContain("Other");
      const current = container.querySelector("input")!;
      expect(current.value).toBe("Draft for later");
      expect(current === note && container.ownerDocument.activeElement === note).toBe(true);
      await render();
      expect(container.textContent).toContain("March");
      expect(container.textContent).toContain("Singular");
      expect(submitted).toHaveLength(0);
    }
    async function checkSliderEdits() {
      const revised = structuredClone(displayCard);
      const components = revised.messages[1]!.updateComponents!.components;
      const slider = components.find(component => component.id === "priority")!;
      Object.assign(slider, { min: 0, max: 10000, steps: 10, value: 5000 });
      const refresh = async () => {
        revised.revision++;
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [structuredClone(revised)] }]));
        await render(daemonScope, bot.id, "ja");
      };
      await refresh();
      expect(container.textContent).toContain("Priority (5,000)");
      const thumb = container.querySelector('input[type="range"]')!;
      await act(async () => thumb.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }) as unknown as Event));
      expect(container.textContent).toContain("Priority (6,000)");
      Object.assign(slider, { component: "Text", text: "Priority removed" });
      delete slider.value;
      delete slider.min;
      delete slider.max;
      delete slider.steps;
      delete slider.label;
      for (const rule of revised.responses!) rule.fieldIds = rule.fieldIds!.filter(id => id !== "priority");
      await refresh();
      expect(container.querySelector("textarea")?.value).toBe("6,000");
    }
    async function checkDraftLabels() {
      const revised = structuredClone(displayCard);
      const components = revised.messages[1]!.updateComponents!.components;
      const items = components.find(component => component.id === "items")!;
      (components[0]!.children as string[]).push("preview");
      components.push({ id: "preview", component: "Metric", label: "Preview", value: { "@path": "/form/note" }, "@catalogId": extension.catalogId });
      const options = items.options as { label: unknown }[];
      options[0]!.label = { "@call": "formatString", args: { value: "Washers for ${/destination}" } };
      components.find(component => component.id === "note")!.label = { "@path": "/title" };
      const refresh = async (destination: string, title: string) => {
        revised.revision++;
        revised.messages[2]!.updateDataModel!.value = { ...dataModel, destination, title, unrelated: revised.revision };
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [structuredClone(revised)] }]));
        await render();
      };
      const note = () => container.querySelector("input")!;
      const washers = () => container.querySelectorAll<HTMLElement>('[role="checkbox"]')[1]!;
      const warnings = () => [...container.querySelectorAll('[role="status"]')].filter(status => status.textContent?.includes("changed"));
      await refresh("Atlas", "Note");
      expect(container.textContent).toContain("Washers for Atlas");
      await act(async () => {
        note().value = "Local edit";
        note().dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
        washers().click();
      });
      expect(container.querySelector("dd")?.textContent).toBe("Local edit");
      expect(container.querySelector("[data-card-highlight]")).toBeNull();
      note().focus();
      note().setSelectionRange(2, 4);
      await refresh("Atlas", "Note");
      expect(container.querySelector("[data-card-highlight]")).toBeNull();
      expect(container.ownerDocument.activeElement === note()).toBe(true);
      expect(note().selectionStart).toBe(2);
      expect(warnings()).toHaveLength(0);
      await refresh("Orion", "Note");
      expect(container.textContent).toContain("Washers for Orion");
      expect(warnings()).toHaveLength(1);
      expect(washers().getAttribute("aria-checked")).toBe("false");
      await refresh("Orion", "Delivery note");
      expect(warnings()).toHaveLength(2);
      expect(container.ownerDocument.activeElement === note()).toBe(true);
      expect(note().value).toBe("Local edit");
      expect(submitted).toHaveLength(0);
    }
    async function checkRepeatRestart() {
      const description = () => container.querySelectorAll("input")[1]!;
      const submit = () => container.querySelectorAll("button")[1]!.click();
      const edit = async (text: string) => act(async () => {
        description().value = text;
        description().dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      const restart = async (requestId?: string, scope = daemonScope) => {
        await act(async () => root.render(null));
        feed = createConversationFeed({ scope, botId: bot.id });
        const snapshot = messageSnapshot([message]);
        if (requestId) snapshot.items[0] = { ...snapshot.items[0]!, kind: "message", message, settled: false, cardStates: [
          { cardId: surfaceId, groupId: "title", outcome: "pending" },
          { cardId: surfaceId, groupId: "details", repeatRequestId: requestId, outcome: {
            card: { messageId: message.id, cardId: surfaceId }, selection: { componentId: "saveDescription", groupId: "details" },
            enteredValues: { description: { text: "Submitted description" } }, botAuthored: { actionName: "describe", label: "Save description" },
          } },
        ] };
        reconcileConversationSnapshot(feed, snapshot);
        await render(scope);
      };
      const anotherView = createConversationFeed({ scope: daemonScope, botId: bot.id });
      reconcileConversationSnapshot(anotherView, messageSnapshot([message]));
      await edit("Submitted description");
      await act(async () => submit());
      // Simulate termination with the HTTP request still in flight.
      await restart(undefined, { ...daemonScope, connectionGeneration: "different" });
      expect(description().value).toBe("");
      expect(description().disabled).toBe(false);
      await restart(crypto.randomUUID());
      expect(submitted).toHaveLength(1);
      expect(description().value).toBe("Submitted description");
      expect(description().disabled).toBe(true);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => submit());
      expect(submitted[1]).toEqual(submitted[0]!);
      await act(async () => receipt.reject(new Error("lost acknowledgment")));
      await restart(submitted[0]!.requestId);
      expect(description().value).toBe("");
      expect(description().disabled).toBe(false);
      expect(submitted).toHaveLength(2);
      await edit("Submitted description");
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => submit());
      expect(submitted[2]!.requestId).not.toBe(submitted[0]!.requestId);
      await act(async () => receipt.reject(new DaemonError(400, { code: "card_check_failed", field: "action.values.description" })));
      await restart();
      expect(description().value).toBe("Submitted description");
      expect(description().disabled).toBe(false);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => submit());
      await act(async () => root.render(null));
      feed = anotherView;
      await render();
      await edit("A newer local description");
      await restart(submitted[3]!.requestId);
      expect(description().value).toBe("A newer local description");
      expect(description().disabled).toBe(false);
      expect(submitted).toHaveLength(4);

      // The native generation resets at bootstrap. A refresh can also replace
      // the button while retaining its decision and original receipt.
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => submit());
      await act(async () => root.render(null));
      const paired = { ...daemonScope, connectionGeneration: "after-launch" };
      removeCardDrafts(origin => origin !== paired.expectedOrigin, paired.connectionGeneration);
      await restart(undefined, paired);
      expect(description().disabled).toBe(true);
      expect(description().value).toBe("A newer local description");
      displayCard.revision++;
      const components = displayCard.messages[1]!.updateComponents!.components;
      components.find(component => component.id === "saveDescription")!.id = "replaceDescription";
      components.find(component => component.id === "root")!.children = ["name", "saveName", "description", "replaceDescription"];
      displayCard.responses = displayCard.responses!.map(rule => rule.groupId === "details" ? { ...rule, componentId: "replaceDescription" } : rule);
      await restart(submitted[4]!.requestId, paired);
      expect(description().value).toBe("");
      expect(description().disabled).toBe(false);
      expect(submitted).toHaveLength(5);
    }
    async function checkNavigationDuringSubmission() {
      const input = () => container.querySelectorAll("input")[1]!;
      const restart = async () => {
        await act(async () => root.render(null));
        await render();
      };
      await act(async () => {
        input().value = "A description to submit";
        input().dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await act(async () => container.querySelectorAll("button")[1]!.click());
      await act(async () => root.render(null));
      await act(async () => receipt.reject(new DaemonError(400, {
        code: "card_check_failed", field: "action.values.description", message: "diagnostic only",
      })));
      await render();
      expect(input().value).toBe("A description to submit");
      expect(input().getAttribute("aria-invalid")).toBe("true");
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => container.querySelectorAll("button")[1]!.click());
      await act(async () => root.render(null));
      await act(async () => receipt.resolve({ ...answer, cardResponse: {
        card: { messageId: message.id, cardId: surfaceId }, selection: { componentId: "saveDescription", groupId: "details" },
        enteredValues: { description: { text: "A description to submit" } }, botAuthored: { actionName: "describe", label: "Save description" },
      } }));
      await restart();
      expect(input().value).toBe("");
      expect(submitted).toHaveLength(2);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => {
        input().value = "A second description";
        input().dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await act(async () => container.querySelectorAll("button")[1]!.click());
      await act(async () => receipt.reject(new Error("lost acknowledgment")));
      await render();
      const retry = () => [...container.querySelectorAll("button")].find(button => button.textContent === "Try again");
      expect(retry()?.disabled).toBe(false);
      applyConversationFrame(feed, itemFrame("22", { kind: "message", position: "1", message, settled: false, cardStates: [
        { cardId: surfaceId, groupId: "title", outcome: "pending" },
      ] }));
      await render();
      expect(input().value).toBe("");
      expect(retry()).toBeUndefined();
      return;
    }
    async function checkDraftInvalidation() {
      const fields = () => [...container.querySelectorAll("input")];
      const edit = (index: number, value: string) => act(async () => {
        const input = fields()[index]!;
        input.value = value;
        input.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await edit(0, "Private project");
      await edit(1, "Private description");
      const remote: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: surfaceId }, selection: { componentId: "saveName", groupId: "title" },
        enteredValues: { name: { value: "Other device" } }, botAuthored: { actionName: "rename", label: "Save name" },
      } };
      applyConversationFrame(feed, messageFrame("22", "2", remote));
      await render();
      expect(fields()[0]!.disabled).toBe(true);
      expect(fields()[0]!.value).toBe("Atlas");
      expect(fields()[1]!.value).toBe("Private description");
      expect(container.textContent).toContain("Other device");
      applyConversationFrame(feed, itemFrame("23", { kind: "message", position: "1", message, settled: true, cardStates: [
        { cardId: surfaceId, groupId: "title", outcome: remote.cardResponse! },
      ] }));
      await render();
      expect(fields()).toHaveLength(0);
      expect(container.textContent).toContain("Other device");
      const restart = async () => {
        await act(async () => root.render(null));
        reconcileConversationSnapshot(feed, messageSnapshot([structuredClone(message)]));
        await render();
        expect(fields().map(input => input.value)).toEqual(["Atlas", ""]);
      };
      await restart();
      await edit(1, "Withdrawn draft");
      applyConversationFrame(feed, messageFrame("22", "1", { ...message, cards: [{ kind: "withdrawn", id: surfaceId, revision: 2,
        reason: "No longer needed", messages: [{ version: "1.0", deleteSurface: { surfaceId } }] }] }));
      await render();
      expect(container.textContent).toContain("No longer needed");
      await restart();
      await render({ ...daemonScope, connectionGeneration: "2" });
      await edit(1, "Previous pairing only");
      await act(async () => root.render(null));
      // The same pairing restarts with generation zero.
      initializeConnection(await daemonBootstrap());
      await render();
      expect(fields()[1]!.value).toBe("Previous pairing only");
      await act(async () => root.render(null));
      const disconnected = installNativeFixture({ protocol, handlers: {
        clear_connection: async () => ({ ...await daemonBootstrap(), connectionGeneration: "1" }),
      } });
      try {
        await disconnectService(daemonScope);
      } finally {
        disconnected();
      }
      initializeConnection(await daemonBootstrap());
      await restart();
      expect(submitted).toHaveLength(0);
      return;
    }
    async function checkLocalRecovery() {
      const fields = () => [...container.querySelectorAll("input")].map(input => input.value);
      const name = before!.querySelector("input")!;
      await act(async () => {
        name.value = "Private name";
        name.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await render(daemonScope, "another-bot");
      expect(fields()).toEqual(["Atlas", ""]);
      await render({ ...daemonScope, expectedOrigin: "https://other.example" });
      expect(fields()).toEqual(["Atlas", ""]);
      await render({ ...daemonScope, connectionGeneration: "2" });
      expect(fields()).toEqual(["Atlas", ""]);
      await act(async () => root.render(null));
      reconcileConversationSnapshot(feed, messageSnapshot([structuredClone(message)]));
      await render();
      expect(fields()).toEqual(["Private name", ""]);
      const revised = structuredClone(displayCard);
      revised.revision++;
      const data = revised.messages[2]!.updateDataModel!.value as typeof dataModel;
      Object.assign(data, { project: { name: "Remote name", description: "Updated description" } });
      const refresh = async () => {
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [structuredClone(revised)] }]));
        await render();
      };
      await refresh();
      expect(fields()).toEqual(["Private name", "Updated description"]);
      const warning = container.querySelector('[role="status"]')!;
      expect(warning?.textContent).toContain("changed");
      expect(container.querySelector("input")?.getAttribute("aria-describedby")?.split(" ")).toContain(warning.id);
      const discard = () => [...container.querySelectorAll("button")].find(button => button.textContent === "Discard draft")!;
      await act(async () => discard().click());
      await act(async () => root.render(null));
      await refresh();
      expect(fields()).toEqual(["Remote name", "Updated description"]);
      expect(container.querySelector('[role="status"]')).toBeNull();
      const description = container.querySelectorAll("input")[1]!;
      await act(async () => {
        description.value = "Text to recover";
        description.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      const components = revised.messages[1]!.updateComponents!;
      const previous = structuredClone(revised);
      components.components = components.components.filter(component => component.id !== "description");
      components.components[0]!.children = ["name", "saveName", "saveDescription"];
      revised.responses![1]!.fieldIds = [];
      revised.revision++;
      await refresh();
      const recovered = () => container.querySelector("textarea");
      expect(recovered()?.value).toBe("Text to recover");
      expect(recovered()?.readOnly).toBe(true);
      expect(recovered()?.getAttribute("aria-label")).toContain("Description");
      await act(async () => root.render(null));
      Object.assign(revised, previous, { revision: 4 });
      await refresh();
      expect(fields()).toEqual(["Remote name", "Updated description"]);
      expect(recovered()?.value).toBe("Text to recover");
      expect(submitted).toHaveLength(0);
      expect(JSON.stringify(selectConversationTimeline(feed))).not.toContain("Private name");
      await act(async () => container.querySelectorAll("button")[1]!.click());
      expect(submitted[0]?.action?.action.metadata.extensions.metheus.values).toBeUndefined();
      expect(JSON.stringify(submitted)).not.toContain("Text to recover");
      await act(async () => discard().click());
      expect(recovered()).toBeNull();
      return;
    }
    async function checkIndependentForms() {
      const [name, description] = [...before!.querySelectorAll("input")] as [HTMLInputElement, HTMLInputElement];
      const [saveName, saveDescription] = [...before!.querySelectorAll("button")] as [HTMLButtonElement, HTMLButtonElement];
      const edit = (input: HTMLInputElement, value: string) => {
        input.value = value;
        input.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      };
      await act(async () => { edit(name, "Orion"); edit(description, "private draft"); });
      await act(async () => saveName.click());
      expect(submitted[0]?.action).toEqual({
        version: "1.0", action: { ...renameProject.action, timestamp: expect.any(String) },
      });
      expect(JSON.stringify(submitted)).not.toContain("private draft");
      await render();
      expect(name.disabled).toBe(true);
      expect(description.disabled).toBe(false);
      const reject = async (id: string) => {
        await act(async () => receipt.reject(new DaemonError(400, {
          code: "card_check_failed", field: `action.values.${id}`, message: "diagnostic only",
        })));
        receipt = Promise.withResolvers<AgentMessage>();
        await render();
      };
      await reject("name");
      expect(name.value).toBe("Orion");
      expect(description.value).toBe("private draft");
      expect(description.hasAttribute("aria-invalid")).toBe(false);
      await act(async () => saveDescription.click());
      await reject("description");
      expect(name.getAttribute("aria-invalid")).toBe("true");
      expect(description.getAttribute("aria-invalid")).toBe("true");
      expect(before!.querySelectorAll('[data-slot="alert"]')).toHaveLength(0);
      await act(async () => saveName.click());
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "saveName", groupId: "title" },
        enteredValues: { name: { value: "Orion" } }, botAuthored: { actionName: "rename", label: "Save name" },
      } };
      applyConversationFrame(feed, messageFrame("22", "2", response));
      await act(async () => receipt.resolve(response));
      await render();
      expect(name.disabled).toBe(true);
      expect(name.value).toBe("Atlas");
      expect(description.disabled).toBe(false);
      expect(description.value).toBe("private draft");
      expect(description.getAttribute("aria-invalid")).toBe("true");
      reconcileConversationSnapshot(feed, messageSnapshot([structuredClone(message), response]));
      await render();
      const remaining = before!.querySelectorAll("input")[1]!;
      expect(remaining.value).toBe("private draft");
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => edit(remaining, "Finished project description"));
      await act(async () => before!.querySelectorAll("button")[1]!.click());
      expect(submitted.at(-1)?.action?.action.metadata.extensions.metheus.values).toEqual({ description: "Finished project description" });
      await act(async () => receipt.resolve({ ...answer, id: 12, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "saveDescription", groupId: "details" },
        enteredValues: { description: { text: "Finished project description" } }, botAuthored: { actionName: "describe", label: "Save description" },
      } }));
      await render();
      expect(remaining.disabled).toBe(false);
      expect(remaining.value).toBe("");
      for (const binding of ["/project/description", "/project", ""]) {
        const crossed = structuredClone(displayCard);
        const button = crossed.messages[1]!.updateComponents!.components.find(component => component.id === "saveName")!;
        button.action = { event: { name: "rename", context: { other: [{ "@path": binding }] } } };
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [crossed] }]));
        await render();
        expect(container.querySelector("button, input")).toBeNull();
      }
      return;
    }
    async function checkWithdrawal() {
      const button = (label: string) => [...container.querySelectorAll("button")].find(element => element.textContent === label)!;
      await act(async () => button("Ship").click());
      await act(async () => receipt.reject(new Error("lost acknowledgment")));
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => button("Refresh").click());
      // A failed Turn never publishes its staged withdrawal.
      reconcileConversationSnapshot(feed, messageSnapshot([message]));
      await render();
      expect(button("Try again")).toBeDefined();
      resizeCard!(180);
      expect(container.querySelector('[style*="height: 180px"]')).toBeNull();
      const withdrawn: AgentMessage = { ...message, cards: [{ kind: "withdrawn", id: surfaceId, revision: 2,
        reason: "Release canceled.", messages: [{ version: "1.0", deleteSurface: { surfaceId } }] }] };
      applyConversationFrame(feed, messageFrame("22", "1", withdrawn));
      await render();
      expect(container.textContent).toContain("Release canceled.");
      resizeCard!(72);
      expect(container.querySelector('[style*="height: 180px"]')?.textContent).toContain("Release canceled.");
      expect(container.querySelector("button")).toBeNull();
      expect(feed.cardSubmissions.size).toBe(0);
      expect(feed.cardResponseFeedback.size).toBe(0);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: surfaceId }, selection: { componentId: "refresh", groupId: "monitor" },
        enteredValues: {}, botAuthored: { actionName: "poll", label: "Refresh" },
      } };
      await act(async () => receipt.resolve(response));
      expect(feed.messages.get(response.id)).toEqual(response);
      reconcileConversationSnapshot(feed, messageSnapshot([withdrawn, response]));
      await render();
      expect(container.textContent).toContain("Release canceled.");
      expect(container.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain("Refresh");
      await submitCardResponse(feed, submitted[0]!, async request => { submitted.push(request); return response; });
      expect(submitted).toHaveLength(2);
      return;
    }
    async function checkIndependentActions() {
      const button = (label: string) => [...container.querySelectorAll("button")].find(element => element.textContent === label)!;
      const ship = button("Ship");
      const hold = button("Hold");
      const refresh = button("Refresh");
      expect(container.ownerDocument.getElementById(refresh.getAttribute("aria-describedby")!)?.textContent).toContain("kept in the Conversation");
      await act(async () => ship.click());
      const first = receipt;
      receipt = Promise.withResolvers<AgentMessage>();
      await render();
      expect(button("Hold").disabled).toBe(true);
      expect(refresh.disabled).toBe(false);
      await act(async () => refresh.click());
      expect(submitted).toHaveLength(2);
      await act(async () => {
        first.reject(new Error("lost acknowledgment"));
        receipt.reject(new DaemonError(400, { code: "card_text_invalid", message: "diagnostic" }));
      });
      await render();
      expect(before!.querySelectorAll('[data-slot="alert"]')).toHaveLength(2);
      expect(before!.querySelector('[role="group"][aria-label="Ship"]')?.textContent).toContain("Try again");
      expect(before!.querySelector('[role="group"][aria-label="Refresh"]')?.textContent).toContain("Enter text");
      expect(refresh.disabled).toBe(false);
      expect(button("Hold").disabled).toBe(true);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => button("Try again").click());
      expect(submitted[2]).toEqual(submitted[0]!);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "ship", groupId: "release" },
        enteredValues: {}, botAuthored: { actionName: "deploy", label: "Ship" },
      } };
      receipt.resolve(response);
      applyConversationFrame(feed, messageFrame("22", "2", response));
      await render();
      expect(before!.querySelectorAll('[data-slot="alert"]')).toHaveLength(1);
      expect(before!.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain("Ship");
      expect(button("Hold")?.disabled ?? true).toBe(true);
      expect(refresh.disabled).toBe(false);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => refresh.click());
      const refreshed: AgentMessage = { ...answer, id: 12, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "refresh", groupId: "monitor" },
        enteredValues: {}, botAuthored: { actionName: "poll", label: "Refresh" },
      } };
      await act(async () => receipt.resolve(refreshed));
      applyConversationFrame(feed, messageFrame("23", "3", refreshed));
      await render();
      const visibleAnswers = () => [...container.querySelectorAll('[aria-label="User message"]')].map(entry => entry.textContent);
      expect(visibleAnswers()).toEqual(["Ship", "Refresh"]);
      reconcileConversationSnapshot(feed, messageSnapshot([message, response, refreshed], "23"));
      applyConversationFrame(feed, messageFrame("24", "2", response));
      await render();
      expect(visibleAnswers()).toEqual(["Ship", "Refresh"]);
      expect(refresh.disabled).toBe(false);
      expect(before!.querySelectorAll('[aria-label="Answered Bot Card"]')).toHaveLength(2);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => refresh.click());
      expect(submitted).toHaveLength(5);
      expect(submitted[4]?.requestId).not.toBe(submitted[3]?.requestId);
      await act(async () => receipt.reject(new Error("lost acknowledgment")));
      const snapshot = messageSnapshot([message, plain]);
      const source = snapshot.items[0]!;
      snapshot.items[0] = { ...source, kind: "message", message, settled: true, cardStates: [
        { cardId: displayCard.id, groupId: "release", outcome: "skipped" },
        { cardId: displayCard.id, groupId: "monitor", outcome: refreshed.cardResponse!, repeatRequestId: submitted[3]!.requestId },
      ] };
      reconcileConversationSnapshot(feed, snapshot);
      await render();
      expect(hold.disabled).toBe(true);
      expect(before!.textContent).toContain("Skipped");
      expect(before!.querySelectorAll('[data-slot="alert"]')).toHaveLength(1);
      const latest = snapshot.items[0]!;
      if (latest.kind === "message") latest.cardStates![1]!.repeatRequestId = submitted[4]!.requestId;
      reconcileConversationSnapshot(feed, snapshot);
      await render();
      expect(before!.querySelectorAll('[data-slot="alert"]')).toHaveLength(0);
      expect(button("Refresh").disabled).toBe(false);
      // A later revision can offer a repeatable rule without reopening a settled key.
      if (latest.kind === "message") delete latest.cardStates![1]!.repeatRequestId;
      reconcileConversationSnapshot(feed, snapshot);
      await render();
      expect(button("Refresh")?.disabled ?? true).toBe(true);
      return;
    }
    async function checkChart() {
      expect(isInteractiveCard(displayCard)).toBe(false);
      const chart = before?.querySelector('figure[aria-label="Build time"]');
      expect(chart?.textContent).toContain("1–4 June 2026");
      const readings = chart?.querySelector<HTMLElement>('[tabindex="0"]');
      readings?.focus();
      expect(readings?.matches(":focus")).toBe(true);
      expect(readings?.textContent).toContain("Mon0 min");
      expect(chart?.textContent).toContain("Tue12 min");
      expect(chart?.textContent).toContain("WedMissing");
      expect(chart?.textContent).toContain("Thu8 min");
      const original = chart?.textContent;
      const readout = () => container.querySelector("figure [data-chart-readout]");
      const pointAt = async (clientX: number, type = "pointermove") => {
        const plot = container.querySelector("figure svg")!;
        plot.getBoundingClientRect = () => new window.DOMRect(70, 20, 300, 80);
        await act(async () => { plot.dispatchEvent(new window.PointerEvent(type, { bubbles: true, clientX, clientY: 60 })); });
      };
      // Wed is missing, exactly halfway between Tue and Thu.
      await pointAt(270);
      expect(readout()?.textContent).toContain("Tue");
      expect(readout()?.textContent).toContain("12 min");
      expect(readout()?.getAttribute("aria-hidden")).toBe("true");
      expect(chart?.querySelector("svg [stroke-dasharray] line")?.getAttribute("x1")).toMatch(/^33\.33/);
      await pointAt(271);
      expect(readout()?.textContent).toContain("Thu");
      await pointAt(271, "pointerout");
      expect(readout()).toBeNull();
      await pointAt(70);
      expect(readout()?.textContent).toContain("0 min");
      const revised = structuredClone(displayCard);
      revised.revision = 2;
      revised.messages.push({ version: "1.0", updateDataModel: { surfaceId, path: "/times/2/value", value: 4 } });
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [revised] }]));
      expect((await render())?.textContent).toContain("Wed4 min");
      expect(readout()).toBeNull();
      // Filling the gap crossfades the two runs from the actual A2UI surfaces.
      expect(container.querySelectorAll("figure svg circle")).toHaveLength(7);
      reconcileConversationSnapshot(feed, messageSnapshot([structuredClone(message)]));
      expect((await render())?.querySelector("figure")?.textContent).toBe(original);
      await pointAt(170);
      expect(readout()?.textContent).toContain("Tue");
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [{ kind: "withdrawn", id: surfaceId,
        revision: 3, reason: "Superseded", messages: [{ version: "1.0", deleteSurface: { surfaceId } }] }] }]));
      await render();
      expect(readout()).toBeNull();
      expect(container.textContent).toContain("Superseded");
      expect(submitted).toHaveLength(0);
      return;
    }
    async function checkStorageReport() {
      expect(before?.textContent).toContain("Included storage10 GB");
      expect(before?.textContent).toContain("Within budget");
      expect(before?.textContent).toContain("May–June 2026");
      expect(before?.textContent).toContain("35 GB");
      expect(before?.textContent).toContain("10–110 GB");
      expect(before?.textContent).toContain("Backup storageMissing");
      expect(before?.querySelectorAll('[role="progressbar"]')).toHaveLength(1);
      const bar = before?.querySelector('[role="progressbar"]');
      expect(bar?.getAttribute("aria-label")).toBe("Metered storage");
      expect(bar?.getAttribute("aria-valuenow")).toBe("35");
      expect(bar?.getAttribute("aria-valuemin")).toBe("10");
      expect(bar?.getAttribute("aria-valuemax")).toBe("110");
      expect(bar?.getAttribute("aria-valuetext")).toContain("35 GB");
      const highlights = () => container.querySelectorAll("[data-card-highlight]");
      const count = () => container.querySelectorAll("dd")[1]!;
      expect(highlights()).toHaveLength(0);
      expect(count().textContent).toBe("2");
      const revise = async (revision: number, value: number, max = 110) => {
        const revised = structuredClone(displayCard);
        revised.revision = revision;
        const components = revised.messages[1]!.updateComponents!.components;
        Object.assign(components.find(item => item.id === "count")!, { value });
        Object.assign(components.find(item => item.id === "quota")!, { max });
        Object.assign(components.find(item => item.id === "limit")!, { value: "12 GB" });
        revised.messages[2]!.updateDataModel!.value = { ...dataModel, used: value, backup: 10 };
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [revised] }]));
        await render();
      };
      await revise(2, 50);
      expect(highlights()).toHaveLength(4);
      expect(count().querySelector('[aria-hidden="true"]')?.textContent).toBe("2");
      expect(count().querySelector(".sr-only")?.textContent).toBe("50");
      expect(container.querySelector('dd')?.textContent).toBe("12 GB");
      expect(container.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow")).toBe("50");
      expect(container.querySelector('[role="progressbar"]')?.getAttribute("aria-valuetext")).toContain("50 GB");
      expect(container.querySelector('[data-slot="progress-indicator"]')?.getAttribute("style")).toContain("25%");
      await revise(3, 60, 210);
      expect(highlights()).toHaveLength(2);
      expect(container.querySelector('[data-slot="progress-indicator"]')?.getAttribute("style")).toContain("25%");
      try {
        await act(async () => setMotion("reduced"));
        expect(count().textContent).toBe("60");
        await revise(4, 70, 210);
        expect(count().textContent).toBe("70");
        expect(highlights()).toHaveLength(2);
        await act(async () => setMotion("off"));
        expect(highlights()).toHaveLength(0);
        await revise(5, 80, 210);
        expect(count().textContent).toBe("80");
        expect(highlights()).toHaveLength(0);
      } finally {
        await act(async () => setMotion("full"));
      }
      expect(count().textContent).toBe("80");
      expect(highlights()).toHaveLength(0);
      await revise(6, 80, 210);
      expect(highlights()).toHaveLength(0);
      expect(submitted).toHaveLength(0);
      return;
    }
    async function checkReorderedMetrics() {
      const rows = () => [...container.querySelectorAll("ul > li")];
      expect(rows().map(row => row.querySelector("dd")?.textContent)).toEqual(["1", "2"]);
      rows()[1]!.querySelector("button")!.focus();
      const changed = structuredClone(displayCard);
      changed.revision++;
      const items = (changed.messages[2]!.updateDataModel!.value as Record<string, object[]>)["mail/items"]!;
      items.reverse();
      Object.assign(items[0]!, { score: 7 });
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [changed] }]));
      await render();
      expect(container.ownerDocument.activeElement === rows()[0]!.querySelector("button")).toBe(true);
      expect(rows()[0]!.querySelector('dd [aria-hidden="true"]')?.textContent).toBe("2");
      expect(rows()[0]!.querySelector("dd .sr-only")?.textContent).toBe("7");
      expect(rows()[1]!.querySelector("dd")?.textContent).toBe("1");
      expect(container.querySelectorAll("[data-card-highlight]")).toHaveLength(1);
      await render(daemonScope, "different-bot");
      expect(container.querySelectorAll("[data-card-highlight]")).toHaveLength(0);
      expect(rows()[0]!.querySelector("dd")?.textContent).toBe("7");
    }
    async function checkItemDrafts() {
      const rows = () => [...container.querySelectorAll("ul > li")];
      const field = (index: number) => rows()[index]!.querySelector("input")!;
      const archive = (index: number) => rows()[index]!.querySelector("button")!;
      expect(selectConversationTimeline(feed, "pending")).toEqual([]);
      await act(async () => {
        for (const [index, note] of ["Invoice draft", "Release draft"].entries()) {
          field(index).value = note;
          field(index).dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
        }
      });
      const reordered = structuredClone(displayCard);
      const update = reordered.messages.find(message => message.updateDataModel)?.updateDataModel;
      const items = (update!.value as Record<string, unknown[]>)["mail/items"]!;
      items.reverse();
      await act(async () => root.render(null));
      reordered.revision++;
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [reordered] }]));
      await render();
      expect(archive(0).textContent).toBe("Archive release notes");
      expect(field(0).value).toBe("Release draft");
      await act(async () => archive(0).click());
      expect(submitted[0]?.action?.action.metadata.extensions.metheus).toEqual({
        revision: 2, itemKey: "msg-2", values: { note: "Release draft" },
      });
      await render();
      expect(field(0).disabled).toBe(true);
      expect(field(1).disabled).toBe(false);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id },
        selection: { componentId: "archive", groupId: "archive", itemKey: "msg-2" },
        enteredValues: { note: { text: "Release draft" } }, botAuthored: { actionName: "archive", label: "Archive release notes" },
      } };
      await act(async () => receipt.resolve(response));
      await render();
      expect(archive(0).disabled).toBe(true);
      expect(field(0).value).toBe("");
      expect(archive(1).disabled).toBe(false);
      expect(field(1).value).toBe("Invoice draft");
      return;
    }
    async function checkEmptyList() {
      expect(isInteractiveCard(displayCard)).toBe(false);
      expect(before?.querySelectorAll("li")).toHaveLength(0);
      expect(before?.querySelector("button")).toBeNull();
      return;
    }
    async function checkListFunctions() {
      expect([...before!.querySelectorAll("li")].map(row => row.textContent)).toEqual(["Choice 1 Tea", "Choice 2 Coffee", "0", "1"]);
      expect(before!.textContent).toContain("Preview Hot");
      const input = before!.querySelector("input")!;
      const edit = async (value: string) => act(async () => {
        input.value = value;
        input.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await edit("Hi");
      expect(before!.textContent).toContain("Preview Hi");
      expect(before!.textContent).toContain("Enter three letters.");
      await edit("Cold");
      expect(before!.textContent).not.toContain("Enter three letters.");
      expect(submitted).toEqual([]);
      expect(opened).toEqual([]);
      return;
    }
    if ("submission" in vector && vector.submission) {
      expect(isInteractiveCard(displayCard)).toBe(true);
      const rows = [...before!.querySelectorAll("ul > li")];
      expect(rows[0]?.textContent).toContain("Invoice in inbox");
      expect(rows[1]?.textContent).toContain("Release notes in inbox");
      const fields = rows.map(row => row.querySelector("input")!);
      const buttons = rows.map(row => row.querySelector("button")!);
      expect(before!.querySelector('[role="list"]')?.getAttribute("aria-label")).toBe("Inbox");
      expect(fields.map(field => field.getAttribute("aria-label"))).toEqual(["Invoice", "Release notes"]);
      expect(rows[1]?.querySelector("label")?.textContent).toBe("Note");
      fields[1]!.focus();
      const { label, action, enteredValues, botAuthored } = vector.submission;
      expect(buttons[1]?.textContent).toBe(label);
      await act(async () => {
        for (const [index, note] of ["Other row", action.values.note].entries()) {
          fields[index]!.value = note;
          fields[index]!.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
        }
      });
      expect(container.ownerDocument.activeElement).toBe(fields[1]!);
      const query = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 202 }));
      try {
        await agentDaemon.send(bot.id, "What is next?", [], daemonScope);
        expect(query).toHaveBeenCalledTimes(1);
        const [url, options] = query.mock.calls[0]!;
        expect(url).toBe("https://daemon.example/bots/bot/messages");
        expect(JSON.parse(String(options?.body))).toEqual({ text: "What is next?", requestId: expect.any(String) });
      } finally {
        query.mockRestore();
      }
      const problem = {
        code: "card_text_too_long", field: "action.values.note", params: { limit: 1024 }, message: "Operator diagnostic only",
      } as const;
      await act(async () => buttons[1]!.click());
      await act(async () => receipt.reject(new DaemonError(400, problem)));
      await render();
      expect(rows[0]?.textContent).not.toContain("Use up to 1,024 characters.");
      expect(rows[1]?.textContent).toContain("Use up to 1,024 characters.");
      expect(fields[1]?.getAttribute("aria-invalid")).toBe("true");
      expect(fields[1]?.closest('[data-slot="field"]')?.getAttribute("data-invalid")).toBe("true");
      expect(before?.textContent).not.toContain(problem.message);
      expect(fields[1]?.disabled).toBe(false);

      receipt = Promise.withResolvers<AgentMessage>();
      submitted.length = 0;
      await act(async () => { buttons[1]!.click(); buttons[0]!.click(); });
      expect(ActionMessageSchema.parse(submitted[0]?.action).action).toMatchObject({
        name: "archive", sourceComponentId: action.componentId, surfaceId, context: botAuthored.context,
        metadata: { extensions: { metheus: { revision: 1, itemKey: "msg-2", values: action.values } } },
      });
      await render();
      expect(buttons.every(button => button.disabled)).toBe(true);
      expect(fields.every(field => field.disabled)).toBe(true);
      await act(async () => receipt.reject(new Error("Lost acknowledgment")));
      await render();
      expect(buttons[0]?.disabled).toBe(true);
      expect(buttons[1]?.textContent).toBe(`Retry ${label}`);
      const retryLabel = buttons[1]!.getAttribute("aria-labelledby")!;
      expect(container.ownerDocument.getElementById(retryLabel)?.textContent).toBe(`Retry ${label}`);
      const retry = [...before!.querySelectorAll("button")].find(button => button.textContent === "Try again")!;
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => retry.click());
      expect(submitted).toHaveLength(2);
      expect(submitted[1]).toEqual(submitted[0]!);
      expect(JSON.stringify(submitted)).not.toContain("Other row");
      expect(JSON.stringify(submitted)).not.toContain("mail/items");
      expect(JSON.stringify(submitted)).not.toContain("dataModel");
      expect(fields[0]?.value).toBe("Other row");
      const { values: _, ...selected } = action;
      const selection = { ...selected, groupId: "archive" };
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection, enteredValues, botAuthored,
      } };
      receipt.resolve(response);
      applyConversationFrame(feed, messageFrame("22", "2", response));
      await render();
      expect(container.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain(label);
      expect(container.querySelector("ul")).toBeNull();

      const oldCard = { ...displayCard, catalogVersion: 0 };
      const oldMessage = { ...message, cards: [oldCard] };
      const snapshot = messageSnapshot([oldMessage]);
      const opened = snapshot.items[0]!;
      const storedResponse: CardResponse = {
        card: { messageId: message.id, cardId: displayCard.id }, selection,
        enteredValues: { ...enteredValues, amount: { value: 12345.6789 }, recipients: { added: ["ops"], removed: ["eng"] } },
        botAuthored: {
          ...botAuthored,
          prefilledValues: { folder: "Shared inbox", count: 5000, code: "005000", recipients: ["fin", "eng"] },
          fields: {
            ...botAuthored.fields,
            folder: { label: "Destination" },
            recipients: { label: "Recipients", optionLabels: { fin: "Finance", ops: "Operations", eng: "Engineering" } },
          },
        },
      };
      const receiptOnly = createConversationFeed();
      reconcileConversationSnapshot(receiptOnly, messageSnapshot([{ ...response, cardResponse: storedResponse }]));
      const history = conversationMarkup(receiptOnly);
      expect(history.match(/aria-label="User message"/g)).toHaveLength(1);
      expect(history).toContain(label);
      expect(history).toContain("Kept Shared inbox");
      expect(history).toContain("12,345.6789");
      expect(history).toContain("Kept 5,000");
      expect(history).toContain("Kept 005000");
      expect(history).toContain("Kept Finance, Added Operations, Removed Engineering");
      expect(history).not.toContain(answer.text);
      for (const [outcome, state] of [
        ["pending", "Pending"], ["skipped", "Skipped"], [storedResponse, "Answered"],
      ] as const) {
        snapshot.items[0] = { ...opened, kind: "message", message: oldMessage,
          settled: outcome !== "pending", cardStates: [{ cardId: oldCard.id, groupId: "archive", outcome }] };
        reconcileConversationSnapshot(feed, snapshot);
        const degraded = await render();
        expect(degraded?.textContent).toContain(summary);
        expect(degraded?.textContent).toContain(state);
        expect(degraded?.textContent).not.toContain("Invoice in inbox");
        expect(degraded?.querySelector("button, input")).toBeNull();
        if (state === "Answered") {
          expect(degraded?.textContent).toContain(label);
          expect(degraded?.textContent).toContain("Save a copy");
          const fields = [...degraded!.querySelectorAll("dl > div")];
          expect(fields.find(field => field.querySelector("dt")?.textContent === "Destination")
            ?.querySelector("dd")?.textContent).toBe("Kept Shared inbox");
          expect(fields.find(field => field.querySelector("dt")?.textContent === "Recipients")
            ?.querySelector("dd")?.textContent).toBe("Kept Finance, Added Operations, Removed Engineering");
        }
      }
      return;
    }
    async function checkBatchForm() {
      const noteField = () => before!.querySelector<HTMLInputElement>('input[value="Quarterly review"]')!;
      const controls = [...before!.querySelectorAll("button")];
      const confirm = controls.find(button => button.textContent === "Confirm all")!;
      const cancel = controls.find(button => button.textContent === "Cancel")!;
      const tab = (label: string) => controls.find(button => button.textContent === label)!;
      expect(noteField().value).toBe("Quarterly review");

      await act(async () => tab("Other tab").click());
      expect(noteField()).toBeNull();
      await act(async () => confirm.click());
      expect(ActionMessageSchema.parse(submitted[0]?.action).action).toMatchObject({
        name: "confirmInventory", surfaceId, sourceComponentId: "confirm", context: { originalTargets: ["washers", "bolts"] },
        metadata: { extensions: { metheus: { revision: 1 } } },
      });
      const rejected = { code: "card_text_invalid", field: "action.values.note", message: "Operator diagnostic only" } as const;
      await act(async () => receipt.reject(new DaemonError(400, rejected)));
      await render();
      expect(before!.querySelector('[data-slot="alert"]')?.textContent).toContain("Enter text in this field.");
      await act(async () => tab("Note tab").click());
      const field = noteField();
      expect(field.getAttribute("aria-invalid")).toBe("true");
      expect(before!.querySelector('[data-slot="alert"]') === null).toBe(true);
      receipt = Promise.withResolvers<AgentMessage>();
      submitted.length = 0;
      expect(before!.querySelectorAll('[role="checkbox"][aria-checked="true"]')).toHaveLength(3);
      expect(before!.querySelector<HTMLInputElement>('input[type="range"]')?.value).toBe("3");
      expect(before!.querySelector<HTMLInputElement>('input[type="date"]')?.value).toBe("2027-03-15");
      const noticeId = cancel.getAttribute("aria-describedby")!;
      expect(confirm.getAttribute("aria-describedby")?.split(" ")).toContain(noticeId);
      expect(before!.textContent?.match(/Answers are sent to the Bot/g)).toHaveLength(1);
      expect(container.ownerDocument.getElementById(noticeId)?.textContent).toContain("kept in the Conversation");
      await act(async () => {
        field.value = "";
        field.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      expect(field.getAttribute("aria-invalid")).toBe("true");
      expect(before!.textContent).toContain("Enter a note.");
      expect(cancel.disabled).toBe(false);
      await act(async () => cancel.click());
      expect(ActionMessageSchema.parse(submitted[0]?.action).action).toMatchObject({
        sourceComponentId: "cancel", metadata: { extensions: { metheus: { values: { note: "" } } } },
      });
      await render();
      expect(confirm.disabled).toBe(true);
      expect(field.disabled).toBe(true);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "cancel", groupId: "inventory" },
        enteredValues: { note: { value: "" } }, botAuthored: { actionName: "cancel", label: "Cancel" },
      } };
      receipt.resolve(response);
      applyConversationFrame(feed, messageFrame("22", "2", response));
      await render();
      expect(container.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain("Cancel");
      expect(container.querySelector("input")).toBeNull();
      reconcileConversationSnapshot(feed, messageSnapshot([message, plain]));
      expect((await render())?.hasAttribute("data-skipped")).toBe(true);
      expect(container.querySelector<HTMLInputElement>('input[value="Quarterly review"]')?.disabled).toBe(true);
      return;
    }
    async function checkButtons() {
      if (!("interactive" in vector)) throw new Error("Expected a button scenario");
      expect(isInteractiveCard(displayCard)).toBe(vector.interactive);
      expect(opened).toEqual([]);
      const button = (label: string) => [...container.querySelectorAll("button")].find(element => element.textContent === label)!;
      const docs = button("Open docs");
      await act(async () => docs.click());
      expect(opened).toEqual([]);
      // happy-dom has no trusted input source. Supply the browser's event flag explicitly.
      const gesture = new browser.MouseEvent("click", { bubbles: true });
      Object.defineProperty(gesture, "isTrusted", { value: true });
      await act(async () => { docs.dispatchEvent(gesture as unknown as Event); });
      expect(opened).toEqual([`${vector.interactive ? "https" : "http"}://example.com/docs`]);
      expect(submitted).toEqual([]);
      if (!vector.interactive) {
        const display = before?.innerHTML;
        applyConversationFrame(feed, messageFrame("22", "2", plain));
        expect((await render())?.innerHTML).toBe(display);
        const timeline = selectConversationTimeline(feed)[0];
        expect(timeline?.kind === "message" && timeline.cards?.[0]?.outcome).toBeUndefined();
        return;
      }
      expect(before?.textContent).toContain("Answers are sent to the Bot");
      const failedId = renderError.error.surfaceId;
      const failed: BotCardPart = { ...displayCard, id: failedId, summary: "<a>Approval granted</a>", messages: [
        { version: "1.0", createSurface: { surfaceId: failedId, catalogId: "https://metheus.app/bot-card/v1",
          components: [
            { id: "root", component: "Column", children: ["bad", "approve"] },
            { id: "bad", component: "Text", text: { "@call": "formatNumber", args: { value: { "@path": "/note" } } } },
            { id: "approve", component: "Button", action: { event: { name: "approve" } }, child: "label" },
            { id: "label", component: "Text", text: "Approve" },
          ],
          dataModel: { note: "private draft" } } },
      ] };
      const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Offline"));
      try {
        reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [failed, displayCard] }]));
        await render();
        await render();
        expect(container.textContent).toContain("Content unavailable");
        expect(container.querySelector("a")).toBeNull();
        expect(container.querySelectorAll("button")).toHaveLength(3);
        expect(fetcher).toHaveBeenCalledTimes(1);
        const [url, options] = fetcher.mock.calls[0]!;
        expect(url).toBe("https://daemon.example/bots/bot/card-errors");
        expect(JSON.parse(String(options?.body))).toEqual(renderError);
        expect(submitted).toEqual([]);
      } finally {
        fetcher.mockRestore();
      }
      await act(async () => { button("Use nightly").click(); button("Use stable").click(); });
      expect(submitted).toHaveLength(1);
      expect(ActionMessageSchema.parse(submitted[0]?.action).action).toMatchObject({
        sourceComponentId: "nightly", name: "choose", userMessage: "Run against every build",
        context: { target: { id: "nightly" }, channel: "preview" },
      });
      await render();
      expect(button("Use nightly").disabled).toBe(true);
      expect(button("Use stable").disabled).toBe(true);
      expect(button("Open docs").disabled).toBe(false);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "nightly", groupId: "channel" },
        enteredValues: {}, botAuthored: { actionName: "choose", label: "Use nightly" },
      } };
      applyConversationFrame(feed, messageFrame("22", "2", response));
      receipt.resolve(response);
      await render();
      expect(container.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain("Use nightly");
      expect(button("Use stable").disabled).toBe(true);
      expect(button("Open docs").disabled).toBe(false);
      expect(container.textContent).not.toContain(answer.text);

      reconcileConversationSnapshot(feed, messageSnapshot([message, plain]));
      expect((await render())?.hasAttribute("data-skipped")).toBe(true);
      expect(container.textContent).toContain("Skipped");
      expect(button("Use nightly").disabled).toBe(true);
      expect(button("Open docs").disabled).toBe(false);
      return;
    }
    async function checkEmptyTable() {
      expect(before!.querySelector("th")?.textContent).toBe("Build");
      expect(before!.querySelector('[role="status"]')?.textContent).toBe("No rows available");
      expect(before!.querySelector("input, button")).toBeNull();
      return;
    }
    async function checkBuildDecisions() {
      expect(isInteractiveCard(displayCard)).toBe(true);
      const button = (label: string) => [...before!.querySelectorAll("button")].find(item => item.textContent === label)!;
      const search = (value: string) => act(async () => {
        const filter = before!.querySelector<HTMLInputElement>('input[type="search"]')!;
        filter.value = value;
        filter.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await act(async () => button("Build").click());
      await act(async () => button("Build").click());
      await act(async () => button("Next page").click());
      expect(before!.querySelector("tbody")?.textContent).toContain("Beta");
      await search("Beta");
      expect(submitted).toHaveLength(0);
      await act(async () => button("Retry").click());
      expect(submitted[0]?.action?.action).toMatchObject({
        sourceComponentId: "retry", context: { job: "second" }, metadata: { extensions: { metheus: { itemKey: "b" } } },
      });
      await render();
      expect(button("Ignore").disabled).toBe(true);
      await search("Gamma");
      expect(button("Ignore").disabled).toBe(false);
      await act(async () => receipt.reject(new Error("Lost acknowledgment")));
      await render();
      expect(button("Retry").disabled).toBe(false);
      expect(button("Try again").closest('[role="group"]')?.getAttribute("aria-label")).toContain("b");
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => button("Try again").click());
      expect(submitted[1]).toEqual(submitted[0]!);
      const response: AgentMessage = { ...answer, cardResponse: {
        card: { messageId: message.id, cardId: displayCard.id }, selection: { componentId: "retry", groupId: "build", itemKey: "b" },
        enteredValues: {}, botAuthored: { actionName: "retry", label: "Retry", context: { job: "second" } },
      } };
      await act(async () => receipt.resolve(response));
      await render();
      expect(button("Retry").disabled).toBe(false);
      await search("Beta");
      expect(button("Retry").disabled).toBe(true);
      expect(button("Ignore").disabled).toBe(true);
      expect(before!.querySelector('[aria-label="Answered Bot Card"]')?.textContent).toContain("b");
      expect(before!.querySelector("tbody tr")?.textContent).toContain("Answered");
      // A paired client can reconnect with just the source item on its timeline page.
      const snapshot = messageSnapshot([message]);
      snapshot.items[0] = { ...snapshot.items[0]!, kind: "message", message, settled: false,
        cardStates: ["c", "b", "a"].map(itemKey => ({ cardId: displayCard.id, groupId: "build", itemKey,
          outcome: itemKey === "b" ? response.cardResponse! : "pending" })),
      };
      reconcileConversationSnapshot(feed, snapshot);
      await render();
      expect(button("Ignore").disabled).toBe(true);
      await search("Alpha");
      expect(button("Ignore").disabled).toBe(false);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => button("Retry").click());
      const updated: BotCardPart = { ...displayCard, revision: 2, messages: [...displayCard.messages,
        { version: "1.0", updateDataModel: { surfaceId, path: "/builds", value: [{ id: "c", name: "Gamma", job: "third" }] } },
      ] };
      const latest = { ...message, cards: [updated] };
      snapshot.items[0] = { ...snapshot.items[0]!, kind: "message", message: latest, settled: false,
        cardStates: [{ cardId: displayCard.id, groupId: "build", itemKey: "c", outcome: "pending" }],
      };
      reconcileConversationSnapshot(feed, snapshot);
      await act(async () => receipt.reject(new DaemonError(400, { code: "card_item_unavailable" })));
      await render();
      expect(container.textContent).toContain("This item is no longer available");
      expect(container.textContent).toContain("No matching rows");
      expect(before!.querySelector("tbody button")).toBeNull();
      expect(before!.querySelector("[inert] button")).toBeNull();
      await search("");
      expect(container.textContent).toContain("Gamma");
      expect(submitted).toHaveLength(3);
      // On reconnect, an earlier chat message cannot skip a newly added request.
      snapshot.items.push({ kind: "message", message: plain, position: "2", settled: true });
      reconcileConversationSnapshot(feed, snapshot);
      await render();
      const current = [...container.querySelectorAll("button")].find(item => item.textContent === "Retry")!;
      expect(current.disabled).toBe(false);
      receipt = Promise.withResolvers<AgentMessage>();
      await act(async () => current.click());
      expect(submitted[3]?.action?.action.metadata.extensions.metheus).toMatchObject({ revision: 2, itemKey: "c" });
      for (const lifetime of ["single_use", "single_use_per_item"] as const) {
        const policy = { ...displayCard, revision: 3, responses: displayCard.responses!.map(rule => ({ ...rule, lifetime })) };
        const source = { ...message, cards: [policy] };
        const synced = messageSnapshot([source, response]);
        const previous = lifetime === "single_use" ? { itemKey: "b", repeatRequestId: "previous" } : {};
        const active = lifetime === "single_use" ? {} : { itemKey: "b" };
        synced.items[0] = { ...synced.items[0]!, kind: "message", message: source, settled: false, cardStates: [
          { cardId: displayCard.id, groupId: "build", ...previous, outcome: response.cardResponse! },
          { cardId: displayCard.id, groupId: "build", ...active, outcome: "pending" },
        ] };
        reconcileConversationSnapshot(feed, synced);
        await render();
        const filter = container.querySelector<HTMLInputElement>('input[type="search"]')!;
        await act(async () => {
          filter.value = "Beta";
          filter.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
        });
        const retry = [...container.querySelectorAll("button")].find(item => item.textContent === "Retry")!;
        expect(retry.disabled).toBe(false);
        await act(async () => retry.click());
        expect(submitted.at(-1)?.action?.action.metadata.extensions.metheus).toMatchObject({ revision: 3, itemKey: "b" });
      }
      return;
    }
    async function checkBuildTable() {
      expect(isInteractiveCard(displayCard)).toBe(false);
      const headers = [...before!.querySelectorAll('th[scope="col"]')];
      expect(headers.map(header => header.textContent)).toEqual(["Build", "Checks", "Coverage", "Completed", "Status"]);
      const cells = [...before!.querySelectorAll("tbody tr:first-child td")];
      expect(cells.map(cell => cell.textContent)).toEqual(["Alpha", "1,000", "12.5%", "Dec 1, 2026", "Ready"]);
      expect(cells[1]!.classList.contains("text-end")).toBe(true);
      expect(cells[4]!.querySelector('[data-slot="badge"]')?.textContent).toBe("Ready");
      expect(before!.querySelectorAll("tbody tr")[1]?.textContent).toBe("Beta10——Failed");
      const committed = structuredClone(displayCard);
      const names = () => [...before!.querySelectorAll("tbody tr td:first-child")].map(cell => cell.textContent);
      const beta = before!.querySelectorAll("tbody tr")[1];
      const sort = headers[1]!.querySelector("button")!;
      expect(sort.type).toBe("button");
      await act(async () => { sort.focus(); sort.click(); });
      expect(container.ownerDocument.activeElement).toBe(sort);
      expect(headers[1]!.getAttribute("aria-sort")).toBe("ascending");
      expect(names()).toEqual(["Gamma", "Beta"]);
      expect(before!.querySelector<HTMLElement>("tbody tr")?.style.opacity).toBe("0");
      expect(before!.querySelector('[inert][aria-hidden="true"]')?.textContent).toContain("Alpha");
      await act(async () => sort.click());
      expect(headers[1]!.getAttribute("aria-sort")).toBe("descending");
      expect(names()).toEqual(["Alpha", "Beta"]);
      expect(before!.querySelectorAll("tbody tr")[1]).toBe(beta!);
      const button = (label: string) => [...before!.querySelectorAll("button")].find(item => item.textContent === label)!;
      expect(button("Previous page").disabled).toBe(true);
      await act(async () => button("Next page").click());
      expect(names()).toEqual(["Gamma", "Delta"]);
      expect(before!.textContent).toContain("Page 2 of 2");
      expect(before!.textContent).toContain("Ask the Bot for more data");
      expect(button("Next page").disabled).toBe(true);
      await act(async () => button("Previous page").click());
      expect(names()).toEqual(["Alpha", "Beta"]);
      await act(async () => button("Next page").click());
      const filter = before!.querySelector<HTMLInputElement>('input[type="search"][aria-label="Filter rows"]')!;
      const search = (value: string) => act(async () => {
        filter.focus();
        filter.value = value;
        filter.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
      });
      await search("fAiLed");
      expect(names()).toEqual(["Beta", "Gamma"]);
      // The DOM fixture has no layout engine. Give Gamma its second-row offset,
      // then sort it to the top without remounting the row.
      const gamma = before!.querySelectorAll<HTMLElement>("tbody tr")[1]!;
      Object.defineProperty(gamma, "offsetTop", { get: () => gamma.previousElementSibling ? 36 : 0 });
      await search("failed ");
      await act(async () => sort.click());
      expect(gamma.style.transform).toBe("translateY(36px)");
      try {
        await act(async () => setMotion("reduced"));
        expect(gamma.style.transform).toBe("");
        await act(async () => sort.click());
        expect(gamma.style.transform).toBe("");
        await act(async () => setMotion("off"));
        await search("12.5%");
        expect(before!.querySelector("[inert]")).toBeNull();
      } finally {
        await act(async () => setMotion("full"));
      }
      expect(before!.querySelector<HTMLElement>("tbody tr")?.style.opacity).toBe("");
      expect(names()).toEqual(["Alpha"]);
      await search("missing");
      expect(before!.textContent).toContain("No matching rows");
      await act(async () => filter.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true }) as unknown as Event));
      expect(filter.value).toBe("");
      expect(container.ownerDocument.activeElement).toBe(filter);
      expect(names()).toEqual(["Alpha", "Beta"]);
      await act(async () => sort.click());
      await search("failed");
      expect(names()).toEqual(["Gamma", "Beta"]);
      await act(async () => button("Reset table").click());
      expect(filter.value).toBe("");
      expect(headers[1]!.hasAttribute("aria-sort")).toBe(false);
      expect(names()).toEqual(["Alpha", "Beta"]);
      await act(async () => sort.click());
      await search("a");
      await act(async () => button("Next page").click());
      filter.focus();
      filter.setSelectionRange(0, 1);
      expect(displayCard).toEqual(committed);
      const reordered = structuredClone(displayCard);
      reordered.revision++;
      const columns = reordered.messages[1]!.updateComponents!.components[0]!.columns as unknown[];
      columns.reverse();
      reordered.messages.push({ version: "1.0", updateDataModel: { surfaceId, path: "/builds", value: [
        { id: "d", name: "Delta", status: "Ready" }, { id: "a", name: "Alpha", checks: 1001, rate: 0.125, date: "2026-12-01", status: "Ready" },
        { id: "c", name: "Gamma", checks: 2 }, { id: "b", name: "Beta", checks: 10 },
      ] } });
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [reordered] }]));
      const revised = (await render())!;
      const searchBox = revised.querySelector<HTMLInputElement>('input[type="search"]')!;
      expect(searchBox.value).toBe("a");
      expect(container.ownerDocument.activeElement).toBe(searchBox);
      expect(searchBox.selectionStart).toBe(0);
      expect(revised.querySelector('[aria-sort="ascending"]')?.textContent).toBe("Checks");
      expect(revised.textContent).toContain("Page 2 of 2");
      expect([...revised.querySelectorAll("tbody tr td:last-child")].map(cell => cell.textContent)).toEqual(["Alpha", "Delta"]);
      expect(revised.querySelectorAll("[data-card-highlight]")).toHaveLength(1);
      expect(revised.querySelector("[data-card-highlight]")?.closest("td")?.textContent).toBe("1,001");
      const refreshed = structuredClone(displayCard);
      refreshed.revision = 3;
      refreshed.messages.push({ version: "1.0", updateDataModel: {
        surfaceId, path: "/builds", value: [{ id: "b", name: "Beta", checks: 0, rate: 0 }],
      } });
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [refreshed] }]));
      expect((await render())?.querySelector("tbody")?.textContent).toBe("Beta00%——");
      expect(submitted).toEqual([]);
      return;
    }
    async function checkComparisonTabs() {
      expect(before?.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe("0");
      expect(before?.querySelector("table")?.textContent).toBe("PlanSeatsTeam10");
      expect(before?.querySelector("svg")?.closest('[aria-hidden="true"][inert]')).not.toBeNull();
      const chart = [...before!.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(tab => tab.textContent === "Chart");
      const first = before!.querySelector<HTMLButtonElement>('[role="tab"]')!;
      await act(async () => first.focus());
      await act(async () => first.dispatchEvent(new browser.KeyboardEvent("keydown", { bubbles: true, key: "ArrowRight" }) as unknown as Event));
      expect(container.ownerDocument.activeElement).toBe(chart!);
      await act(async () => chart!.click());
      expect(chart?.getAttribute("aria-selected")).toBe("true");
      const image = before!.querySelector("img")!;
      expect(image.getAttribute("src")).toBe("https://example.com/chart.png");
      expect(image.getAttribute("alt")).toBe("Plan chart");
      expect(image.getAttribute("aria-label")).toBe("Seats per plan");
      expect(image.getAttribute("referrerpolicy")).toBe("no-referrer");
      await act(async () => image.dispatchEvent(new browser.Event("error") as unknown as Event));
      expect(before?.querySelector('[role="status"]')?.textContent).toBe("Content unavailable");
      expect(before?.querySelector("img")).toBeNull();
      chart!.focus();
      reconcileConversationSnapshot(feed, messageSnapshot([{ ...message, cards: [{ ...displayCard, revision: 2 }] }]));
      await render();
      const selected = before!.querySelector('[role="tab"][aria-selected="true"]');
      expect(selected?.textContent).toBe("Chart");
      expect(container.ownerDocument.activeElement === selected).toBe(true);
      return;
    }
    async function checkRefusedImage() {
      expect(before?.querySelector("img")).toBeNull();
      expect(before?.textContent).toBe("Internal chart");
      return;
    }
    async function checkDisplaySummary() {
      expect(before?.querySelector("strong")?.textContent).toBe("Build results");
      expect(before?.textContent).toContain("Preview chart");
      expect(before?.querySelector("img")).toBeNull();
      expect(before?.querySelector('[role="separator"]')).not.toBeNull();
      expect(before?.textContent).toContain("Checks42Passing");
      const display = before?.innerHTML;

      reconcileConversationSnapshot(feed, messageSnapshot([user, message, { ...user, id: 12, text: "Thanks." }]));
      const after = await render();
      expect(container.textContent).toContain("Thanks.");
      expect(after).toBe(before);
      expect(after?.innerHTML).toBe(display);
      expect(selectConversationTimeline(feed)).toContainEqual({
        kind: "message", message, cards: [
          { card: displayCard, messageId: message.id, outcome: undefined },
          { card, messageId: message.id, outcome: "skipped" },
        ],
      });
    }
  } finally {
    await act(async () => root.unmount());
    element.remove();
    restoreNative();
    environment.window = originalWindow;
    Object.assign(environment, originalGlobals);
    if (originalAct === undefined) delete environment.IS_REACT_ACT_ENVIRONMENT;
    else environment.IS_REACT_ACT_ENVIRONMENT = originalAct;
    await browser.happyDOM.abort();
  }
});

test("startup and reconnect request a live stream without a cursor", async () => {
  const controller = new AbortController();
  const baseUrl = "https://daemon.example";
  const otherUrl = "https://other-daemon.example";
  const marker = "event: caught_up\ndata: null\n\n";
  const alert = (sequence: string, kind: DeviceNotification["kind"], summary?: string) =>
    `event: device_notification\ndata: ${JSON.stringify({ sequence, bot: "another-bot", botName: "Another Bot", kind, summary,
      destination: kind === "actionable_failure" ? "scheduled_tasks" : "conversation",
    })}\n\n`;
  const liveAlert = alert("120", "actionable_failure");
  const summary = "Which build should I check?";
  const sse = (body: string) => new Response(body, { headers: { "content-type": "text/event-stream" } });
  let paired = true;
  const pair = async (origin: string, code: string) => {
    expect(origin).toBe(otherUrl);
    expect(code).toBe("pairing-code");
    throw { code: "protocol_version_mismatch", baseUrl: origin, protocolVersion: 0 };
  };
  const restoreNative = installNativeFixture({
    protocol,
    baseUrl: () => paired ? baseUrl : null,
    handlers: {
      pair_remote_connection: args => pair(String(args.baseUrl), String(args.code)),
      clear_connection: async ({ reason, scope }) => {
        expect(reason).toBe("disconnect");
        expect(scope).toEqual({ expectedOrigin: baseUrl, connectionGeneration: "0" });
        paired = false;
        return { ...await daemonBootstrap(), connectionGeneration: "1" };
      },
    },
  });
  const fetcher = spyOn(globalThis, "fetch");
  let streams = 0;
  fetcher.mockImplementation((async (url: string | URL | Request) => String(url) === `${baseUrl}/bots`
    ? Response.json([bot])
    : String(url) === `${baseUrl}/health` ? Response.json(daemonHealth)
    : sse(++streams === 1
      ? alert("100", "background_result") + marker + liveAlert
      : alert("121", "actionable_failure") + marker + alert("122", "background_result", summary))) as typeof fetch);
  const notifications: DeviceNotification[] = [];

  try {
    initializeConnection(await daemonBootstrap());
    await pairService({ serviceUrl: otherUrl, code: " pairing-code " });
    expect(connectionState()).toMatchObject({ paired: true, pending: false, serviceUrl: baseUrl });
    expect(connectionState().problem).toEqual({ code: "desktop_pairing_protocol_mismatch" });
    expect(fetcher).not.toHaveBeenCalled();
    expect(await agentDaemon.bots(undefined, daemonScope)).toEqual([bot]);
    await syncConversations(
      (signal, receive) => followConversationSync({ expectedOrigin: baseUrl, connectionGeneration: "0" }, signal, receive),
      AbortSignal.any([controller.signal, AbortSignal.timeout(2000)]),
      {
        notify: notification => {
          notifications.push(notification);
          if (notification.sequence === "122") controller.abort();
        },
        reconnectDelayMs: 0,
      },
    );
    expect(fetcher.mock.calls.map(([url, options]) => {
      const headers = new Headers(options?.headers);
      return [url, headers.get("Authorization"), headers.get("Last-Event-ID"), headers.get("x-metheus-protocol-version")];
    })).toEqual([
      [`${baseUrl}/bots`, "Bearer fixture-pairing", null, String(protocol.version)],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", null, String(protocol.version)],
      [`${baseUrl}/health`, null, null, null],
      [`${baseUrl}/conversations/events`, "Bearer fixture-pairing", null, String(protocol.version)],
    ]);
    expect(notifications).toEqual([
      { sequence: "120", botName: "Another Bot", kind: "actionable_failure", bot: "another-bot", destination: "scheduled_tasks" },
      { sequence: "122", bot: "another-bot", botName: "Another Bot", kind: "background_result", destination: "conversation", summary },
    ]);
  } finally {
    await disconnectService({ expectedOrigin: baseUrl, connectionGeneration: "0" });
    fetcher.mockRestore();
    restoreNative();
  }
});

test.each([
  { name: "protocol-14 daemon just below the supported minimum", local: false, reconnect: false, health: { protocolVersion: 14 }, version: 14, guidance: "On the computer running the Agent Daemon" },
  { name: "protocol-6 remote on first stream connection", local: false, reconnect: false, health: { protocolVersion: 6 }, version: 6, guidance: "On the computer running the Agent Daemon" },
  { name: "remote pairing at the local address", local: false, baseUrl: "http://127.0.0.1:8765", reconnect: false, health: { protocolVersion: 6 }, version: 6, guidance: "On the computer running the Agent Daemon" },
  { name: "version-0 local on first stream connection", local: true, baseUrl: "http://127.0.0.1:8765", reconnect: false, health: {}, version: 0, guidance: "Stop the running Agent Daemon" },
  { name: "protocol-7 daemon on reconnect", local: false, reconnect: true, health: { protocolVersion: 7 }, version: 7, guidance: "On the computer running the Agent Daemon" },
])("$name blocks the desktop", async ({ local, baseUrl = "https://daemon.example", reconnect, health, version, guidance }) => {
  const daemon = { baseUrl: "http://127.0.0.1:8765", paired: local, mode: null, managed: false } satisfies LocalDaemonInfo;
  const restoreNative = installNativeFixture({ protocol: chatWaitProtocol, baseUrl });
  const fetcher = spyOn(globalThis, "fetch");
  if (reconnect) {
    fetcher.mockResolvedValueOnce(Response.json({ ...daemonHealth, protocolVersion: chatWaitProtocol.version }))
      .mockResolvedValueOnce(new Response("", { headers: { "content-type": "text/event-stream" } }));
  }
  fetcher.mockImplementation((async (url: string | URL | Request) => {
    if (String(url) !== `${baseUrl}/health`) throw new Error("An incompatible daemon must not receive an authenticated request");
    return Response.json({ service, instanceId: fixtureDaemonInstanceId, ...health });
  }) as typeof fetch);
  try {
    await syncConversations(
      (signal, receive) => followConversationSync({ expectedOrigin: baseUrl, connectionGeneration: "0" }, signal, receive),
      AbortSignal.timeout(1000),
      { reconnectDelayMs: 0 },
    );
    const html = renderToStaticMarkup(inEnglish(createElement(QueryClientProvider, { client: new QueryClient() },
      createElement(AgentDesktop, { daemon, paired: true, baseUrl }))));
    expect(html).toContain(guidance);
    expect(html).toContain(`>Protocol ${version}<`);
    expect(html).toContain(`>Protocol ${chatWaitProtocol.version}<`);
    expect(html).not.toContain("New Bot");
    expect(html).not.toContain("Connect to an Agent Daemon");
    expect(fetcher.mock.calls.map(([url]) => url)).toEqual(reconnect
      ? [`${baseUrl}/health`, `${baseUrl}/conversations/events`, `${baseUrl}/health`]
      : [`${baseUrl}/health`]);
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
    fetcher.mockRestore();
    restoreNative();
  }
});

const localNow = "2026-03-15T00:02:00-04:00";

test("Library sync refreshes ranked pages with new cursors even when All is newer or absent", async () => {
  const baseUrl = daemonScope.expectedOrigin;
  const restoreNative = installNativeFixture({ protocol, baseUrl });
  const client = new QueryClient();
  const requests: unknown[] = [];
  let revision = 1;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, init) => {
    expect(url).toBe(`${baseUrl}/bots/${bot.id}/library/search`);
    expect(init?.method).toBe("POST");
    const body = JSON.parse(String(init?.body));
    requests.push(body);
    return Response.json({ bot_id: bot.id, library_revision: revision, items: [], local_now: localNow,
      next_cursor: body.cursor ? null : `cursor-${revision}` });
  }) as typeof fetch);
  try {
    initializeConnection(await daemonBootstrap());
    const search = { filter: "files", query: "季度" } as const;
    const query = daemonQueries.library(daemonScope, bot.id, search);
    const observer = new InfiniteQueryObserver(client, query);
    let loaded = Promise.withResolvers<void>();
    const close = observer.subscribe(result => {
      if (!result.isFetching && result.isSuccess) loaded.resolve();
      if (result.isError) loaded.reject(result.error);
    });
    await loaded.promise;
    await observer.fetchNextPage();
    for (revision of [2, 5, 6]) {
      if (revision === 5) client.setQueryData(daemonQueries.library(daemonScope, bot.id).queryKey, {
        pageParams: [null], pages: [{ bot_id: bot.id, library_revision: 5, items: [], next_cursor: null, local_now: localNow }],
      });
      loaded = Promise.withResolvers<void>();
      refreshBotLibraries(client, daemonScope, revision === 6 ? undefined : { bot_id: bot.id, library_revision: revision });
      await loaded.promise;
      expect(observer.getCurrentResult().data?.pageParams).toEqual([null, `cursor-${revision}`]);
    }
    expect(requests).toEqual([1, 2, 5, 6].flatMap(value => [search, { ...search, cursor: `cursor-${value}` }]));
    close();
  } finally {
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("a Library change replaces a pending filtered read even before any page has loaded", async () => {
  const baseUrl = daemonScope.expectedOrigin;
  const restoreNative = installNativeFixture({ protocol, baseUrl });
  const client = new QueryClient();
  const first = deferredResponse<Response>();
  const page = (revision: number) => Response.json({ bot_id: bot.id, library_revision: revision,
    items: [], next_cursor: null, local_now: localNow });
  let reads = 0;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async url => {
    if (url !== `${baseUrl}/bots/${bot.id}/library?filter=media`) throw new Error(`Unexpected request ${url}`);
    return ++reads === 1 ? first.request() : page(3);
  }) as typeof fetch);
  try {
    initializeConnection(await daemonBootstrap());
    const observer = new InfiniteQueryObserver(client, daemonQueries.library(daemonScope, bot.id, { filter: "media", query: "" }));
    const loaded = Promise.withResolvers<void>();
    const close = observer.subscribe(result => { if (result.isSuccess) loaded.resolve(); });
    await first.started;
    refreshBotLibraries(client, daemonScope, { bot_id: bot.id, library_revision: 3 });
    first.resolve(page(1));
    await loaded.promise;
    expect(observer.getCurrentResult().data?.pages[0]?.library_revision).toBe(3);
    expect(reads).toBe(2);
    close();
  } finally {
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("paired transcription commits refresh search, title, badge and coverage and reconnect never replays a request", async () => {
  const baseUrl = daemonScope.expectedOrigin;
  const restoreNative = installNativeFixture({ protocol, baseUrl });
  const client = new QueryClient();
  const stop = new AbortController();
  const encoder = new TextEncoder();
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  let revision = 1;
  const unexpected: string[] = [];
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, options) => {
    if (url === `${baseUrl}/health`) return Response.json(daemonHealth);
    if (url === `${baseUrl}/conversations/events`) {
      return new Response(new ReadableStream<Uint8Array>({ start(controller) {
        stream = controller;
        controller.enqueue(encoder.encode("event: caught_up\ndata: null\n\n"));
      } }), { headers: { "content-type": "text/event-stream" } });
    }
    const path = `${baseUrl}/bots/${bot.id}/library`;
    if (url === `${path}/bill/transcription` && !options?.method) return Response.json({ document_revision: 4,
      total_pages: 2, completed_pages: revision === 3 ? [1, 2] : revision === 2 ? [1] : [], active_requests: revision < 3 ? ["remote"] : [] });
    if (url === `${path}/search` && options?.method === "POST" && JSON.parse(String(options.body)).query === "invoice") {
      return Response.json({ bot_id: bot.id, library_revision: revision, local_now: localNow, next_cursor: null,
        items: revision < 2 ? [] : [{ document_id: "bill", title: "Invoice 93", parse_status: revision < 3 ? "needs_ocr" : "ready" }] });
    }
    unexpected.push(`${options?.method} ${url}`);
    throw new Error("Unexpected dispatch");
  }) as typeof fetch);
  try {
    initializeConnection(await daemonBootstrap());
    const results = new InfiniteQueryObserver(client, daemonQueries.library(daemonScope, bot.id, { filter: "all", query: "invoice" }));
    const coverage = new QueryObserver(client, daemonQueries.transcriptionStatus(daemonScope, bot.id, "bill"));
    const closeSearch = results.subscribe(() => {});
    const closeCoverage = coverage.subscribe(() => {});
    let refreshed = Promise.withResolvers<void>();
    const sync = syncConversations((signal, receive) => followConversationSync(daemonScope, signal, receive), stop.signal, {
      refreshLibraries: async change => { await refreshBotLibraries(client, daemonScope, change); refreshed.resolve(); }, reconnectDelayMs: 0,
    });
    await refreshed.promise;
    expect(results.getCurrentResult().data?.pages[0]?.items).toEqual([]);
    expect(coverage.getCurrentResult().data?.active_requests).toEqual(["remote"]);
    refreshed = Promise.withResolvers<void>();
    revision = 2;
    stream.enqueue(encoder.encode(`event: library_changed\ndata: ${JSON.stringify({ bot_id: bot.id, library_revision: 2 })}\n\n`));
    await refreshed.promise;
    expect(results.getCurrentResult().data?.pages[0]?.items[0]).toMatchObject({ title: "Invoice 93", parse_status: "needs_ocr" });
    expect(coverage.getCurrentResult().data?.completed_pages).toEqual([1]);
    refreshed = Promise.withResolvers<void>();
    revision = 3;
    stream.close();
    await refreshed.promise;
    expect(results.getCurrentResult().data?.pages[0]?.items[0]?.parse_status).toBe("ready");
    expect(coverage.getCurrentResult().data).toMatchObject({ completed_pages: [1, 2], active_requests: [] });
    expect(unexpected).toEqual([]);
    closeSearch();
    closeCoverage();
    stop.abort();
    await sync;
  } finally {
    stop.abort();
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("an open Library follows committed revisions and catches up after an offline removal", async () => {
  const baseUrl = daemonScope.expectedOrigin;
  const restoreNative = installNativeFixture({ protocol, baseUrl });
  const client = new QueryClient();
  const stop = new AbortController();
  const encoder = new TextEncoder();
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  let connections = 0;
  const reads: number[] = [];
  let revision = 0;
  const change = (revision: number, id = bot.id) =>
    `event: library_changed\ndata: ${JSON.stringify({ bot_id: id, library_revision: revision })}\n\n`;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async url => {
    if (url === `${baseUrl}/health`) return Response.json(daemonHealth);
    if (url === `${baseUrl}/conversations/events`) {
      connections++;
      return new Response(new ReadableStream<Uint8Array>({ start(controller) {
        stream = controller;
        controller.enqueue(encoder.encode(change(99) + "event: caught_up\ndata: null\n\n"));
      } }), { headers: { "content-type": "text/event-stream" } });
    }
    if (url !== `${baseUrl}/bots/${bot.id}/library`) throw new Error(`Unexpected request to ${url}`);
    reads.push(revision);
    const items = revision === 1 || revision === 3
      ? [{ title: "Inventory", parse_status: revision === 1 ? "pending" : "ready" }] : [];
    return Response.json({ bot_id: bot.id, library_revision: revision, items, next_cursor: null, local_now: localNow });
  }) as typeof fetch);
  try {
    initializeConnection(await daemonBootstrap());
    const query = daemonQueries.library(daemonScope, bot.id);
    // Reopening must read even if the previous page is still considered fresh.
    client.setQueryData(query.queryKey, { pageParams: [null], pages: [
      { bot_id: bot.id, library_revision: 0, items: [], next_cursor: null, local_now: localNow },
    ] });
    const observer = new InfiniteQueryObserver(client, { ...query, staleTime: Infinity });
    let loaded = Promise.withResolvers<void>();
    const close = observer.subscribe(result => {
      if (result.isSuccess && !result.isStale && !result.isFetching) loaded.resolve();
    });
    await loaded.promise;
    loaded = Promise.withResolvers<void>();
    const sync = syncConversations((signal, receive) => followConversationSync(daemonScope, signal, receive), stop.signal, {
      refreshLibraries: change => refreshBotLibraries(client, daemonScope, change), reconnectDelayMs: 0,
    });
    await loaded.promise;
    loaded = Promise.withResolvers<void>();
    revision = 1;
    stream.enqueue(encoder.encode(change(1)));
    await loaded.promise;
    expect(observer.getCurrentResult().data?.pages[0]?.items[0]?.parse_status).toBe("pending");
    loaded = Promise.withResolvers<void>();
    revision = 3;
    stream.enqueue(encoder.encode(change(1) + change(2, "other") + change(3)));
    await loaded.promise;
    expect(observer.getCurrentResult().data?.pages[0]?.items[0]?.parse_status).toBe("ready");
    loaded = Promise.withResolvers<void>();
    stream.close();
    revision = 4;
    await loaded.promise;
    expect(observer.getCurrentResult().data?.pages[0]?.items).toEqual([]);
    expect(connections).toBe(2);
    expect(reads).toEqual([0, 0, 1, 3, 4]);
    close();
    stop.abort();
    await sync;
  } finally {
    stop.abort();
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("switching Bots or connection generations discards late Library pages and deletion evicts only the missing Bot", async () => {
  const bootstrap = { connectionGeneration: "0" };
  const restoreNative = installNativeFixture({ protocol, baseUrl: daemonScope.expectedOrigin, bootstrap });
  const client = new QueryClient();
  const first = deferredResponse<Response>();
  const oldGeneration = deferredResponse<Response>();
  const page = (id: string, revision: number) => ({ bot_id: id, library_revision: revision, items: [], next_cursor: null, local_now: localNow });
  const cached = (id: string, revision: number) => ({ pageParams: [null], pages: [page(id, revision)] });
  let reads = 0;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async url => {
    if (url === `${daemonScope.expectedOrigin}/bots/${bot.id}/library`) return first.request();
    if (url !== `${daemonScope.expectedOrigin}/bots/other/library`) throw new Error(`Unexpected request to ${url}`);
    if (bootstrap.connectionGeneration === "1") return Response.json(page("other", 1));
    return ++reads === 1 ? Response.json(page("other", 5)) : oldGeneration.request();
  }) as typeof fetch);
  try {
    initializeConnection(await daemonBootstrap());
    const original = daemonQueries.library(daemonScope, bot.id);
    const other = daemonQueries.library(daemonScope, "other");
    const observer = new InfiniteQueryObserver(client, original);
    const loaded = Promise.withResolvers<void>();
    const close = observer.subscribe(result => { if (result.isSuccess) loaded.resolve(); });
    await first.started;
    observer.setOptions(other);
    first.resolve(Response.json(page(bot.id, 8)));
    await loaded.promise;
    expect(observer.getCurrentResult().data).toEqual(cached("other", 5));
    expect(client.getQueryData(original.queryKey)).toBeUndefined();
    close();

    const late = client.fetchInfiniteQuery(other);
    await oldGeneration.started;
    bootstrap.connectionGeneration = "1";
    initializeConnection(await daemonBootstrap());
    const current = { ...daemonScope, connectionGeneration: "1" };
    const active = daemonQueries.library(current, "other");
    await client.fetchInfiniteQuery(active);
    oldGeneration.resolve(Response.json(page("other", 6)));
    await expect(late).rejects.toThrow();
    expect(client.getQueryData(other.queryKey)).toEqual(cached("other", 5));
    expect(client.getQueryData(active.queryKey)).toEqual(cached("other", 1));
    const kept = daemonQueries.library(current, bot.id);
    client.setQueryData(kept.queryKey, cached(bot.id, 2));
    retainBotLibraries(client, current, [bot]);
    expect(client.getQueryState(active.queryKey)).toBeUndefined();
    expect(client.getQueryData(kept.queryKey)).toEqual(cached(bot.id, 2));
    expect(client.getQueryData(other.queryKey)).toEqual(cached("other", 5));
  } finally {
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
});

test("paired desktop catches up on other Bots and keeps terminal requests closed", async () => {
  const controller = new AbortController();
  const baseUrl = "https://daemon.example";
  const restoreNative = installNativeFixture({
    protocol,
    baseUrl,
  });
  const request = (id: string, bot: string): CredentialRequest => ({
    id, bot, status: "pending", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  });
  const pending = request("missed", "other-bot");
  const terminals = (["fulfilled", "declined", "stale"] as const).map(status => ({
    ...request(status, `bot-${status}`), status,
  }));
  const address = { sequence: "50", kind: "credential_request_required", destination: "conversation", botName: "Other Bot", bot: pending.bot, requestId: pending.id } as const;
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
  const botRefreshes: number[] = [];
  const snapshotStarted = Promise.withResolvers<void>();
  const terminalsReceived = Promise.withResolvers<void>();
  let attention: ReadonlyMap<string, CredentialRequest> = new Map();
  const reconnected = Promise.withResolvers<void>();
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, options) => {
    const headers = new Headers(options?.headers);
    if (url === `${baseUrl}/health`) {
      expect(headers.has("Authorization")).toBe(false);
      return Response.json(daemonHealth);
    }
    expect(headers.get("Authorization")).toBe("Bearer fixture-pairing");
    expect(headers.get("x-metheus-protocol-version")).toBe(String(protocol.version));
    if (url === `${baseUrl}/conversations/events`) {
      connections += 1;
      const body = new ReadableStream<Uint8Array>({ start(stream) {
        stream.enqueue(encoder.encode(marker));
        if (connections === 1) {
          stream.enqueue(encoder.encode(encode("device_notification", address).repeat(2)));
          stream.close();
        } else {
          live = stream;
        }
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
      (signal, receive) => followConversationSync({ expectedOrigin: baseUrl, connectionGeneration: "0" }, signal, receive),
      AbortSignal.any([controller.signal, AbortSignal.timeout(2000)]),
      {
        notify: notification => notifications.push(notification), reconnectDelayMs: 0,
        refreshBots: () => botRefreshes.push(connections),
        credentials: {
          loadPending: signal => agentDaemon.pendingCredentialRequests(signal, { expectedOrigin: baseUrl, connectionGeneration: "0" }),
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
    // List changes, profile edits and terminal requests can arrive during reconnect catch-up.
    expect(botRefreshes).toEqual([1, 2]);
    live.enqueue(encoder.encode(encode("unknown_workspace_event", null)));
    live.enqueue(encoder.encode(encode("bot_list_changed", null)));
    live.enqueue(encoder.encode(encode("bot_profile_changed", pending.bot)));
    live.enqueue(encoder.encode(terminals.map(update => encode("credential_request", update)).join("")));
    await terminalsReceived.promise;
    snapshot.resolve();
    await reconnected.promise;
    expect(botRefreshes).toEqual([1, 2, 2, 2]);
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
    restoreNative();
  }
});

test("Device Notifications deduplicate within each stream after an offline restore", async () => {
  const controller = new AbortController();
  const seen: string[] = [];
  let stream = 0;
  await syncConversations(async (_signal, receive) => {
    const send = (sequence: string) => receive({
      event: "device_notification", data: { sequence, kind: "background_result", destination: "conversation", bot: bot.id, botName: bot.name },
    });
    send("119");
    receive({ event: "caught_up" });
    if (++stream === 1) {
      send("120");
      send("120");
    } else {
      send("3");
      send("3");
      send("2");
      send("4");
      controller.abort();
    }
  }, controller.signal, { notify: notification => seen.push(notification.sequence), reconnectDelayMs: 0 });
  expect(seen).toEqual(["120", "3", "4"]);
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
    const html = renderToStaticMarkup(inEnglish(createElement(AgentMessageAttachments, {
      scope: daemonScope,
      botId: bot.id,
      message: selectOrderedMessages(feed)[0]!,
      connected: true,
      reuseDisabled: false,
      onReuse: () => {},
    })));

    expect([...html.matchAll(/aria-label="(View [^"]+\.png[^"]*)"/g)].map(match => match[1])).toEqual([...expected]);
    expect(html.match(/>\+\d+</g) ?? []).toEqual(count === 5 ? [">+3<"] : []);
    if (count === 5) expect(html).toMatch(/>\+3<\/span><span[^>]*>Content unavailable<\/span>/);
    expect(html).toContain('aria-label="View notes.txt"');
    expect(html).toContain('aria-label="Reuse notes.txt"');
  }
});

test("a live committed message preserves separate evidence in a list and a table without nesting controls in links", () => {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([user]));
  const item = "- [Price](https://example.org)";
  const cell = `${item}\n\n| Cost |\n| --- |\n| **42**`;
  const text = `${cell} |`;
  const locator = { chunkIndex: 1, sectionPath: "Terms", pageNumber: null, slideNumber: null, sheet: null, rowStart: null, rowEnd: null, cellRange: null };
  const citation = { title: "Budget", botId: bot.id, documentId: "doc", documentRevision: 2, locator };
  applyConversationFrame(feed, messageFrame("22", "2", { ...reply, text, citations: [
    { ...citation, afterUtf16: item.length }, { ...citation, afterUtf16: cell.length },
  ] }));
  const html = conversationMarkup(feed);
  expect(html).toMatch(/Price<\/a><button[^>]*title="Budget · Terms"/);
  expect(html).toMatch(/<td><strong>42<\/strong><button[^>]*title="Budget · Terms"/);
});

test("citations after Markdown-trimmed whitespace stay with their claim across paragraphs", () => {
  const first = "First. ";
  const text = `${first}\n\nSecond.  `;
  const cite = (afterUtf16: number, title: string) => ({
    botId: bot.id, documentId: "doc", documentRevision: 1, afterUtf16, title,
    locator: { chunkIndex: 0, sectionPath: null, pageNumber: null, slideNumber: null, sheet: null, rowStart: null, rowEnd: null, cellRange: null },
  });
  const html = renderSyncedReply(text, [], [cite(first.length, "First source"), cite(text.length, "Second source")]);
  expect(html).toMatch(/First\.\s*<button[^>]*title="First source · Passage 1"[^>]*>.*?<\/button><\/p>/);
  expect(html).toMatch(/Second\.\s*<button[^>]*title="Second source · Passage 1"[^>]*>.*?<\/button><\/p>/);
});

test("restored Bot replies place verified citations at UTF-16 claim boundaries without breaking Markdown", () => {
  const first = "📊 **First**";
  const second = `${first} &amp; second`;
  const third = `${second}, [third](https://example.org)`;
  const text = `${third}. [[cite:fake]] [Not evidence](library://doc) <button>fake</button>`;
  const cite = (afterUtf16: number, title: string) => ({
    botId: bot.id, documentId: "doc", documentRevision: 4, afterUtf16, title,
    locator: { chunkIndex: 2, sectionPath: null, pageNumber: 3, slideNumber: null, sheet: null, rowStart: null, rowEnd: null, cellRange: null },
  });
  const html = renderSyncedReply(text, [], [cite(second.length, "B.pdf"), cite(first.length, "A.pdf"),
    cite(third.length, "C.pdf"), cite(third.length, "D.pdf"), cite(1, "split emoji"), cite(text.length + 1, "out of bounds")]);
  expect(html).toContain("📊 <strong>First</strong>");
  expect(html).toMatch(/<\/strong><button[^>]+>.*?A\.pdf · Page 3.*?<\/button> &amp; second<button[^>]+>.*?B\.pdf · Page 3/);
  expect(html).toMatch(/third<\/a><button[^>]+>.*?C\.pdf · Page 3.*?<\/button><button[^>]+>.*?D\.pdf · Page 3/);
  expect(html.match(/<button\b/g)).toHaveLength(4);
  expect(html).toContain("[[cite:fake]]");
  expect(html).not.toContain("library://");
});

function renderSyncedReply(text: string, attachments: NonNullable<AgentMessage["attachments"]> = [], citations: NonNullable<AgentMessage["citations"]> = []) {
  const feed = createConversationFeed();
  reconcileConversationSnapshot(feed, messageSnapshot([{ ...reply, text, attachments, citations }]));
  return renderToStaticMarkup(inEnglish(createElement(ConversationMessage, {
    message: selectOrderedMessages(feed)[0]!,
    attachmentContext: { scope: daemonScope, botId: bot.id, connected: true, reuseDisabled: false, onReuse: () => {} },
  })));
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

test("an image-only Bot reply in the Conversation Snapshot shows the Workspace images in call order", () => {
  const html = renderSyncedReply("", workspaceImages);
  expect([...html.matchAll(/aria-label="(View [^"]+)"/g)].map(match => match[1])).toEqual([
    "View chart.png", "View graph.png",
  ]);
});
