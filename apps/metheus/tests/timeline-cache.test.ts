import { expect, test } from "bun:test";
import type { ConversationItem } from "../src/lib/agentDaemon.ts";
import { createConversationFeed, reconcileConversationSnapshot } from "../src/lib/conversationSession.ts";
import { TimelineCache } from "../src/lib/timelineCache.ts";
import { conversationSnapshot } from "./helpers/conversation-snapshot-wire.ts";
import { memoryTimelineCacheStore } from "./helpers/memoryTimelineCache.ts";

const key = { daemon: "https://daemon.example", bot: "bot" };
const protocolVersion = () => 7;

function message(position: number, settled = true): ConversationItem {
  return { kind: "message", position: String(position), settled, message: { id: position, role: "user", text: String(position) } };
}

test("ChatWait never crosses the IndexedDB Timeline cache boundary", async () => {
  const timeline = new TimelineCache(memoryTimelineCacheStore(), () => 19).forBot(key);
  const items = [message(4)];
  const snapshot = { ...conversationSnapshot, items, hasEarlier: false };
  expect(snapshot.chatWait).toBeDefined();
  const saved: unknown[] = [];
  reconcileConversationSnapshot(createConversationFeed(), snapshot, {
    ...timeline,
    saveSnapshot: page => {
      saved.push(page);
      return timeline.saveSnapshot(page);
    },
  });
  expect(saved).toEqual([{ items, unsettled: [], hasEarlier: false }]);
  expect(await timeline.readBefore("5", 10)).toEqual({ items, hasEarlier: false });
});

test("overlapping and touching Timeline pages merge when the gap is filled", async () => {
  const cache = new TimelineCache(memoryTimelineCacheStore(), protocolVersion);
  const timeline = cache.forBot(key);
  const first = message(2);
  const middle = message(8);
  const latest = message(15);
  await timeline.savePage("5", { items: [first], hasEarlier: false });
  await timeline.saveSnapshot({ items: [latest], unsettled: [], hasEarlier: true });
  expect(await timeline.readBefore("15", 30)).toBeUndefined();

  await timeline.savePage("15", { items: [middle], hasEarlier: true });
  await timeline.savePage("8", { items: [first], hasEarlier: false });
  expect(await timeline.readBefore("16", 30)).toEqual({ items: [first, middle, latest], hasEarlier: false });
});

test("live items extend coverage through skipped positions and leave a hole for unsettled items", async () => {
  const timeline = new TimelineCache(memoryTimelineCacheStore(), protocolVersion).forBot(key);
  const first = message(5);
  const pending = message(9, false);
  const final = message(15);
  await timeline.saveSnapshot({ items: [first], unsettled: [], hasEarlier: false });
  await timeline.saveLive("5", pending);
  await timeline.saveLive("9", final);

  expect(await timeline.readBefore("16", 30)).toEqual({ items: [final], hasEarlier: true });
  expect(await timeline.readBefore("10", 30)).toBeUndefined();
  expect(await timeline.readBefore("9", 30)).toEqual({ items: [first], hasEarlier: false });

  const settled = message(9);
  await timeline.saveLive("15", settled);
  expect(await timeline.readBefore("16", 30)).toEqual({ items: [first, settled, final], hasEarlier: false });
});

test("settled collaboration references remain revocable when a desktop reconnects", async () => {
  const timeline = new TimelineCache(memoryTimelineCacheStore(), () => 21).forBot(key);
  const card: ConversationItem = { kind: "collaboration", position: "9", settled: true, collaboration: {
    id: "request", version: 9, direction: "incoming", sender: "sender", recipient: key.bot, originatingMessage: 1,
    task: "Read the minutes", output: "answer", source: { title: "Board minutes", documentId: "minutes", documentRevision: 3 }, deadline: 1000,
    budget: { durationMs: 600000, review: { calls: 1, outputTokens: 256 }, answer: { calls: 1, outputTokens: 1536 },
      report: { calls: 1, outputTokens: 768 } },
    progress: { status: "completed", text: "Approved", citations: [], extraction_methods: [], report: { status: "reported" } },
  } };
  await timeline.saveSnapshot({ items: [message(5), card, message(11)], unsettled: [], hasEarlier: false });
  expect(await timeline.readBefore("12", 10)).toEqual({ items: [message(11)], hasEarlier: true });
  expect(await timeline.readBefore("11", 10)).toBeUndefined();
});

test("ordinary discovery links require fresh history even after an older desktop cached the settled message", async () => {
  const store = memoryTimelineCacheStore();
  const timeline = new TimelineCache(store, () => 21).forBot(key);
  const reply = { id: 9, role: "assistant", text: "Found the decision." } as const;
  const linked: ConversationItem = { kind: "message", position: "9", settled: true, message: { ...reply,
    sourceLinks: [{ id: "saved", botId: "peer", botName: "Records", messageId: 7 }] } };
  await timeline.savePage("12", { items: [message(5), linked, message(11)], hasEarlier: false });
  expect(await timeline.readBefore("12", 10)).toEqual({ items: [message(11)], hasEarlier: true });
  expect(await timeline.readBefore("11", 10)).toBeUndefined();

  await store.withBot({ ...key, daemon: `21:${key.daemon}` }, "readwrite", async tx => {
    await tx.remember({ item: linked, cachedAt: 1 });
    tx.saveRanges([{ start: 0n, end: 11n }]);
  });
  expect(await timeline.readBefore("11", 10)).toBeUndefined();
  const redacted = { ...linked, message: reply };
  await timeline.saveLive("11", redacted);
  expect(await timeline.readBefore("11", 10)).toEqual({ items: [message(5), redacted], hasEarlier: false });
});

test("startup and Bot list cleanup remove history for missing pairings and Bots", async () => {
  const store = memoryTimelineCacheStore();
  const cache = new TimelineCache(store, protocolVersion);
  const current = cache.forBot(key);
  const deleted = cache.forBot({ ...key, bot: "deleted" });
  const disconnected = cache.forBot({ ...key, daemon: "https://old.example" });
  const page = { items: [message(7)], unsettled: [], hasEarlier: false };
  await Promise.all([current.saveSnapshot(page), deleted.saveSnapshot(page), disconnected.saveSnapshot(page)]);

  const failing = new TimelineCache({ ...store, remove: async () => { throw new Error("storage unavailable"); } }, protocolVersion);
  await expect(failing.remove("https://old.example")).rejects.toThrow("storage unavailable");

  const reopened = new TimelineCache(store, protocolVersion);
  await reopened.removeUnpairedDaemons(key.daemon);
  await reopened.removeMissingBots(key.daemon, new Set([key.bot]));
  expect(await disconnected.readBefore("8", 30)).toBeUndefined();
  expect(await deleted.readBefore("8", 30)).toBeUndefined();
  expect(await current.readBefore("8", 30)).toEqual({ items: page.items, hasEarlier: false });

  await reopened.removeUnpairedDaemons(undefined);
  expect(await current.readBefore("8", 30)).toBeUndefined();
});

test("cleanup removes the newest expired item and all earlier items from coverage", async () => {
  const week = 7 * 24 * 60 * 60 * 1000;
  let now = 0;
  const cache = new TimelineCache(memoryTimelineCacheStore(), protocolVersion, () => now);
  const timeline = cache.forBot(key);
  const expired = message(7);
  await timeline.saveSnapshot({ items: [expired], unsettled: [], hasEarlier: true });
  now = week;
  const first = message(2);
  const recent = message(9);
  await timeline.saveSnapshot({ items: [first, expired, recent], unsettled: [], hasEarlier: false });
  await cache.cleanup(key.daemon);
  expect(await timeline.readBefore("10", 30)).toEqual({ items: [first, expired, recent], hasEarlier: false });

  now += 1;
  await cache.cleanup(key.daemon);
  expect(await timeline.readBefore("10", 30)).toEqual({ items: [recent], hasEarlier: true });
  expect(await timeline.readBefore("8", 30)).toBeUndefined();
});
