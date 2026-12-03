import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalPrompt } from "../src/components/AgentConversation.tsx";
import type { BotApproval } from "../src/lib/agentDaemon.ts";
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
  applyConversationFrame(feed, { id: "1", event: "approval", data: pending });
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
  applyConversationFrame(feed, { id: "2", event: "approval", data: stale });
  expect([...feed.approvals.values()]).toEqual([stale]);
});
