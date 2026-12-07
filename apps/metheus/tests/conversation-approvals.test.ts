import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalPrompt } from "../src/components/AgentConversation.tsx";
import type { BotApproval, ConversationItem } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed, loadEarlierTimelinePage, reconcileConversationSnapshot, selectConversationTimeline } from "../src/lib/conversationSession.ts";
import { TimelineCache } from "../src/lib/timelineCache.ts";
import { memoryTimelineCacheStore } from "./helpers/memoryTimelineCache.ts";

test("an older pending approval stays visible without being cached and reflects another client's decision", async () => {
  const feed = createConversationFeed();
  const pending = {
    id: "approval-fixture", bot: "bot-fixture", botName: "Proofreader",
    tool: "edit", target: "Agent Daemon host", operation: "/workspace/draft.txt",
    status: "pending" as const, reason: "An Always ask rule matches.",
  };
  const item = { kind: "approval", position: "8", settled: false, approval: pending } as const;
  const bot = { id: pending.bot, name: pending.botName, duties: null, allowAutonomousTaskCreation: true };
  const latest: ConversationItem = {
    kind: "message", position: "41", settled: true,
    message: { id: 41, role: "assistant", text: "The draft is ready for review." },
  };
  const store = memoryTimelineCacheStore();
  const key = { daemon: "https://daemon.example", bot: bot.id };
  const cache = new TimelineCache(store, () => 6).forBot(key);
  const cachedItems = async () => {
    const [daemon] = await store.daemons();
    if (daemon === undefined) return [];
    return store.withBot({ daemon, bot: key.bot }, "readonly", async tx =>
      (await tx.newestItems({ start: 0n, end: 41n }, 30)).map(record => record.item));
  };
  reconcileConversationSnapshot(feed, {
    bot, cursor: "10", items: [latest], unsettled: [item], hasEarlier: true, work: [], provisional: [],
  }, cache);
  const message = { kind: "message", message: latest.message } as const;
  expect(selectConversationTimeline(feed)).toEqual([message]);
  expect(selectConversationTimeline(feed, "pending")).toEqual([{ kind: "approval", approval: pending }]);
  expect(await cachedItems()).toEqual([latest]);

  await loadEarlierTimelinePage(feed, async before => {
    expect(before).toBe("41");
    return { items: [item], hasEarlier: false };
  }, cache);
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "approval", approval: pending }, message]);
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(await cachedItems()).toEqual([latest]);

  const resolved = { ...pending, status: "allowed" as const, reason: "Approved in Chat. An Always ask rule matches." };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: resolved } });
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "approval", approval: resolved }, message]);
  expect(feed.cursor).toBe("15");
});

test("credential approval renders metadata as text and retains it when the decision arrives", () => {
  const feed = createConversationFeed();
  const pending: BotApproval = {
    id: "vault-use", bot: "bot-fixture", botName: "Proofreader",
    tool: "http_request", target: "https://api.example.com:8443", operation: "POST",
    status: "pending", reason: "A Vault Credential requires approval for this request.",
    credentialDetail: {
      credentialLabels: ["<Demo token>", "Demo login"],
      fieldNames: ["password", "token"],
      method: "POST", targetHost: "api.example.com:8443", plaintextCommandAccess: false,
    },
  };
  const item = { kind: "approval", position: "8", settled: false, approval: pending } as const;
  applyConversationFrame(feed, { id: "10", event: "item", data: item });
  const markup = renderToStaticMarkup(createElement(ApprovalPrompt, {
    approval: feed.approvals.get(pending.id)!, disabled: false, respond: async () => true,
  }));
  expect(markup).toContain("POST");
  expect(markup).toContain("https://api.example.com:8443");
  expect(markup).toContain("&lt;Demo token&gt;, Demo login");
  expect(markup).toContain("password, token");
  expect(markup).toContain("Approve once");
  expect(markup).not.toContain("<Demo token>");
  expect(markup).not.toContain("will read plaintext");

  const stale = { ...pending, status: "stale" as const };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: stale } });
  expect([...feed.approvals.values()]).toEqual([stale]);
});
