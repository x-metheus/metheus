import { expect, test } from "bun:test";
import { applyConversationFrame, createConversationFeed } from "../src/lib/conversationSession.ts";

test("the Conversation replaces a pending approval with the outcome from another client", () => {
  const feed = createConversationFeed();
  const pending = {
    id: "approval-fixture", bot: "bot-fixture", botName: "Proofreader",
    tool: "edit", target: "Agent Daemon host", operation: "/workspace/draft.txt",
    status: "pending" as const, reason: "An Always ask rule matches.",
  };
  expect(applyConversationFrame(feed, { id: "1", event: "approval", data: pending }).changed).toBe(true);
  expect(feed.approvals.get(pending.id)).toEqual(pending);
  const resolved = { ...pending, status: "allowed" as const, reason: "Approved in Chat. An Always ask rule matches." };
  applyConversationFrame(feed, { id: "2", event: "approval", data: resolved });
  expect([...feed.approvals.values()]).toEqual([resolved]);
  expect(feed.cursor).toBe("2");
});
