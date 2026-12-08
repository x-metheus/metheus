import { expect, test } from "bun:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalPrompt, ToolActivity } from "../src/components/AgentConversation.tsx";
import type { BotApproval, ConversationItem } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed, loadEarlierTimelinePage, reconcileConversationSnapshot, selectConversationTimeline } from "../src/lib/conversationSession.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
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
  const key = { daemon: "https://daemon.example", bot: bot.id };
  const cache = new TimelineCache(memoryTimelineCacheStore(), () => 6).forBot(key);
  const cachedItems = async () => (await cache.readBefore("42", 30))?.items;
  reconcileConversationSnapshot(feed, {
    bot, cursor: "10", items: [latest], unsettled: [item], hasEarlier: true, work: [], provisional: [],
    activityStatus: null, nativeDesktopConsentPending: false,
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
  expect(await cache.readBefore("41", 30)).toBeUndefined();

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
  const markup = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: ["en"], children: createElement(ApprovalPrompt, {
      approval: feed.approvals.get(pending.id)!, disabled: false, respond: async () => true,
    }),
  }));
  expect(markup).toContain("POST");
  expect(markup).toContain("https://api.example.com:8443");
  expect(markup).toContain("&lt;Demo token&gt;, Demo login");
  expect(markup).toContain("password, token");
  expect(markup).toContain("Approve once");
  expect(markup).toContain("A Vault Credential requires approval for this request.");
  expect(markup).not.toContain("<Demo token>");
  expect(markup).not.toContain("will read plaintext");

  const coded = { ...pending, reason: { code: "approval_credential_required" as const, message: "English operator diagnostic" } };
  const localized = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: ["ja"], children: createElement(ApprovalPrompt, {
      approval: coded, disabled: false, respond: async () => true,
    }),
  }));
  expect(localized).toContain("このリクエストで保存済み認証情報を使うには承認が必要です。");
  expect(localized).not.toContain("English operator diagnostic");

  const stale = { ...pending, status: "stale" as const };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: stale } });
  expect([...feed.approvals.values()]).toEqual([stale]);
});

test("Precheck activity uses the Display Language and quotes external tool detail", async () => {
  const view = createElement(DisplayLanguageProvider, {
    preferredLanguages: ["ja"], children: [
      createElement(ToolActivity, {
        key: "precheck",
        tool: { id: "precheck", name: "Release feed", kind: "precheck", status: "failed",
          problem: { code: "precheck_timed_out", message: "English Precheck diagnostic" } },
        disabled: false, retry: async () => {},
      }),
      createElement(ToolActivity, {
        key: "mcp",
        tool: { id: "mcp", name: "Inventory", status: "failed",
          problem: { code: "tool_mcp_failed", message: "English MCP diagnostic", output: "External detail [redacted]" } },
        disabled: false, retry: async () => {},
      }),
      createElement(ToolActivity, {
        key: "legacy",
        tool: { id: "legacy", name: "Read", status: "failed", reason: "Saved failure reason" },
        disabled: false, retry: async () => {},
      }),
    ],
  });
  const rendered = document.createElement("div");
  const globals = { window: document.defaultView, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  document.body.append(rendered);
  const root = createRoot(rendered);
  try {
    await act(async () => root.render(view));
    expect(rendered.textContent).toContain("「Release feed」の事前チェック");
    expect(rendered.textContent).toContain("事前チェックが入力の読み取り中にタイムアウトしました。");
    expect(rendered.textContent).toContain("MCP サーバーがツールの呼び出しを完了できませんでした。");
    expect(rendered.textContent).toContain("Saved failure reason");
    expect(rendered.textContent).not.toContain("English");
    expect(rendered.textContent).not.toContain("External detail [redacted]");
    const details = rendered.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
    expect(details.textContent).toBe("詳細");
    await act(async () => details.click());
    expect(rendered.querySelector("q")?.textContent).toBe("External detail [redacted]");
  } finally {
    await act(async () => root.unmount());
    rendered.remove();
    Object.assign(globalThis, previous);
  }
});
